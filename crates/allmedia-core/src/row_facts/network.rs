//! Whether there is a network at all.
//!
//! Nobody is asked for this alone, no address of ours and no ping service.
//! It is decided from what happens to the downloads: when several hosts can't
//! be reached one after the other and none answers in between, the fault is
//! not theirs. One dead host is never that. From then on, a host that a
//! waiting download needs anyway is asked now and then, with growing pauses,
//! and the first answer of any kind ends it.

use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
    time::{Duration, Instant},
};

use allmedia_net::{Net, NetError, Url, header::HeaderValue};
use allmedia_store::JobId;
use tokio::{net::TcpStream, task::JoinSet};
use tracing::{debug, info};

use crate::Unreached;

/// The pause after the first look for the network. It doubles with each.
pub(super) const FIRST_PAUSE: Duration = Duration::from_secs(5);
pub(super) const LONGEST_PAUSE: Duration = Duration::from_secs(60);

/// How far apart two hosts may have failed to count together. A download can
/// need a minute to give up.
const TOGETHER: Duration = Duration::from_secs(90);

/// So many hosts that say nothing are no coincidence.
const SILENT: usize = 2;

/// So many are none either if they refuse the connection. That takes more,
/// because a refusal mostly comes from the machine itself, over a network
/// that works; but some routers give it for all of a network that is down.
const SILENT_OR_REFUSING: usize = 3;

/// How long one look may take in all. The limits of [`Net`] for connecting and
/// for an answer are shorter and come first: only they tell a server that is
/// not there from one that is silent.
const PATIENCE: Duration = Duration::from_secs(60);

/// How long a server may take to accept a connection and nothing more.
const TO_ACCEPT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub(crate) struct Network {
    /// Off, it is never down: see [`crate::CoreConfig::wait_for_network`].
    is_on: bool,
    pauses: (Duration, Duration),
    /// Hosts that could not be reached since anything has answered.
    silent: HashMap<String, Silent>,
    down: Option<Down>,
}

#[derive(Debug)]
struct Silent {
    last: Instant,
    refused: bool,
    is_doubtful: bool,
    jobs: HashSet<JobId>,
    /// When each of its servers failed last.
    servers: HashMap<String, Instant>,
}

/// One server that could not be reached.
#[derive(Debug)]
pub(crate) struct Miss<'a> {
    pub(crate) server: &'a Unreached,
    /// The job would wait for the network if that is why.
    pub(crate) job: Option<JobId>,
    /// The network had just come back, and still the server was not there. So
    /// it may well be gone for a reason of its own, and there must be one more
    /// that is not like this.
    pub(crate) is_doubtful: bool,
}

#[derive(Debug)]
struct Down {
    next: Instant,
    pause: Duration,
    is_looking: bool,
    /// When each server was asked last, by a look or by a download.
    asked: HashMap<String, Instant>,
    /// The one to ask next, whatever that says.
    first: Option<String>,
    /// Jobs that have failed for this, which nobody has marked yet.
    to_mark: Vec<JobId>,
}

impl Network {
    pub(crate) fn new(is_on: bool, first_pause: Duration, longest_pause: Duration) -> Self {
        Self {
            is_on,
            pauses: (first_pause, longest_pause),
            silent: HashMap::new(),
            down: None,
        }
    }

    pub(crate) fn is_down(&self) -> bool {
        self.down.is_some()
    }

    pub(crate) fn missed(&mut self, now: Instant, miss: Miss<'_>) {
        if !self.is_on {
            return;
        }
        if let Some(down) = &mut self.down {
            down.to_mark.extend(miss.job);
            down.asked.insert(miss.server.server.clone(), now);
            return;
        }
        self.silent
            .retain(|_, host| now.saturating_duration_since(host.last) <= TOGETHER);
        let host = self.silent.entry(host_of(&miss.server.server));
        let host = host.or_insert_with(|| Silent {
            last: now,
            refused: true,
            is_doubtful: true,
            jobs: HashSet::new(),
            servers: HashMap::new(),
        });
        host.last = now;
        host.refused &= miss.server.refused;
        host.is_doubtful &= miss.is_doubtful;
        host.jobs.extend(miss.job);
        host.servers.insert(miss.server.server.clone(), now);

        let saying_nothing = self.silent.values().filter(|host| !host.refused).count();
        let is_enough = saying_nothing >= SILENT || self.silent.len() >= SILENT_OR_REFUSING;
        if is_enough && self.silent.values().any(|host| !host.is_doubtful) {
            info!(hosts = self.silent.len(), "no network: nothing answers");
            let (mut asked, mut to_mark) = (HashMap::new(), Vec::new());
            for host in std::mem::take(&mut self.silent).into_values() {
                asked.extend(host.servers);
                to_mark.extend(host.jobs);
            }
            self.down = Some(Down {
                next: now + self.pauses.0,
                pause: self.pauses.0,
                is_looking: false,
                asked,
                first: None,
                to_mark,
            });
        }
    }

    /// Something has answered, or nobody needs the network any more.
    pub(crate) fn answered(&mut self) {
        self.silent.clear();
        if self.down.take().is_some() {
            info!("no longer without a network");
        }
    }

    /// The jobs that have failed because the network is down, once.
    pub(crate) fn take_waiting(&mut self) -> Vec<JobId> {
        let to_mark = self.down.as_mut().map(|down| &mut down.to_mark);
        to_mark.map(std::mem::take).unwrap_or_default()
    }

    /// The user wants something from `server` now, so there is no point in
    /// waiting out the pause.
    pub(crate) fn hurry(&mut self, now: Instant, server: String) {
        if let Some(down) = &mut self.down {
            down.next = now;
            down.pause = self.pauses.0;
            down.first.get_or_insert(server);
        }
    }

    /// Whether it is time for a look.
    pub(crate) fn is_due(&self, now: Instant) -> bool {
        let is_due = |down: &Down| !down.is_looking && now >= down.next;
        self.down.as_ref().is_some_and(is_due)
    }

    /// Which of the servers that jobs wait for is to be asked now, if any: the
    /// one that was not asked for the longest time, so first of all one that
    /// nobody has tried: those that have just failed may be gone for a reason
    /// of their own. The caller asks it and tells what came of it with
    /// [`Network::looked`].
    pub(crate) fn whom_to_ask(&mut self, now: Instant, servers: &[String]) -> Option<String> {
        if !self.is_due(now) {
            return None;
        }
        let down = self.down.as_mut()?;
        let first = down.first.take().filter(|first| servers.contains(first));
        let longest_ago = || servers.iter().min_by_key(|s| down.asked.get(*s)).cloned();
        let server = first.or_else(longest_ago)?;
        down.asked.insert(server.clone(), now);
        down.is_looking = true;
        Some(server)
    }

    /// What a look has found.
    pub(crate) fn looked(&mut self, now: Instant, is_there: bool) {
        if is_there {
            self.answered();
        } else if let Some(down) = &mut self.down {
            down.is_looking = false;
            // Unless somebody was in a hurry meanwhile.
            if down.first.is_none() {
                down.next = now + down.pause;
                down.pause = (down.pause * 2).min(self.pauses.1);
            }
        }
    }
}

/// Whether two servers are one host for this.
pub(crate) fn is_same_host(server: &str, other: &str) -> bool {
    host_of(server) == host_of(other)
}

/// What a look at a server finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Seen {
    /// Nobody that could be reached.
    Nobody,
    /// It takes connections, and nothing came of one in the time for
    /// connecting. A download that needs it ends as if nobody were there.
    Accepts,
    /// A download gets as far as this too: see [`NetError::unreached`].
    Answers,
}

/// Asks `server` for nothing much. Whatever it says, it is there, and also if
/// it says nothing once there is a connection.
///
/// It goes by the same as a download that fails ([`NetError::unreached`]), but
/// for one case: a server that is silent while the connection is made secure
/// looks to a download like one that is not there. So when the time for
/// connecting has run out, a bare connection tells the two apart, or the wait
/// for it would never end.
pub(crate) async fn ask(net: Net, server: &str) -> Seen {
    let Ok(link) = Url::parse(server) else {
        return Seen::Nobody;
    };
    // The header is for servers that would send a whole page all the same.
    let request = net.request(allmedia_net::Method::HEAD, link);
    let request = request.header("range", HeaderValue::from_static("bytes=0-0"));
    let Ok(request) = request.build() else {
        return Seen::Nobody;
    };
    // Any address will do: the job asks the same server.
    let answer = tokio::time::timeout(PATIENCE, net.send_once(request, |_| true)).await;
    match answer {
        Ok(Ok(_)) => Seen::Answers,
        // It hung up, is silent, talks some other language, or has a
        // certificate that is no good. Or the proxy is there and says no.
        Ok(Err(e @ (NetError::Transport(_) | NetError::Proxy { .. }))) => {
            let seen = match e.unreached() {
                None => Seen::Answers,
                // Through a proxy this is the proxy, so nobody is asked
                // around it.
                Some(unreached) if has_timed_out(&e) && accepts(unreached).await => Seen::Accepts,
                Some(_) => Seen::Nobody,
            };
            debug!(?seen, "looked for the network: {e}");
            seen
        }
        Ok(Err(e)) => {
            debug!("couldn't look for the network: {e}");
            Seen::Nobody
        }
        Err(_) => Seen::Nobody,
    }
}

fn has_timed_out(e: &NetError) -> bool {
    match e {
        NetError::Transport(e) => e.is_timeout(),
        NetError::Proxy { source, .. } => source.as_ref().is_some_and(|e| e.is_timeout()),
        _ => false,
    }
}

/// Whether `server` takes a connection. Nothing is sent over it.
async fn accepts(server: &Url) -> bool {
    let (Some(host), Some(port)) = (server.host_str(), server.port_or_known_default()) else {
        return false;
    };
    // An IPv6 address stands in brackets in a link.
    let host = host.trim_matches(['[', ']']);
    let accepts = async {
        let Ok(addresses) = tokio::net::lookup_host((host, port)).await else {
            return false;
        };
        // All at once: one of a kind that doesn't work here says nothing until
        // the time is up.
        let mut tries = JoinSet::new();
        for address in addresses {
            tries.spawn(TcpStream::connect(address));
        }
        while let Some(tried) = tries.join_next().await {
            if matches!(tried, Ok(Ok(_))) {
                return true;
            }
        }
        false
    };
    let accepts = tokio::time::timeout(TO_ACCEPT, accepts).await;
    accepts.unwrap_or(false)
}

/// What the servers of a link are counted by. Two of one site are one host, as
/// a site that is down takes all of its servers with it: of a name the last
/// two parts count. That can take two sites for one ("a.co.uk" and "b.co.uk"),
/// which is the safe side. On this machine every port is a program of its own.
fn host_of(server: &str) -> String {
    let Ok(link) = Url::parse(server) else {
        return server.to_owned();
    };
    let host = link.host_str().unwrap_or_default();
    let address: Option<IpAddr> = host.trim_matches(['[', ']']).parse().ok();
    match address {
        Some(address) if address.is_loopback() => {
            format!("{host}:{}", link.port_or_known_default().unwrap_or(0))
        }
        Some(_) => host.to_owned(),
        None => {
            let mut parts = host.trim_end_matches('.').rsplitn(3, '.');
            let (last, before) = (parts.next(), parts.next());
            [before, last]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(".")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    fn silent(server: &str) -> Unreached {
        Unreached {
            server: server.into(),
            ..Unreached::default()
        }
    }

    fn refusing(server: &str) -> Unreached {
        Unreached {
            refused: true,
            ..silent(server)
        }
    }

    fn miss(server: &Unreached, job: Option<JobId>) -> Miss<'_> {
        Miss {
            server,
            job,
            is_doubtful: false,
        }
    }

    fn network() -> (Network, Instant) {
        (
            Network::new(true, FIRST_PAUSE, LONGEST_PAUSE),
            Instant::now(),
        )
    }

    #[test]
    fn one_dead_host_is_not_the_network() {
        let (mut network, start) = network();
        // The same site under all of its names, and again and again.
        for n in 0..30 {
            let now = start + SECOND * n;
            for server in [
                "https://site.example",
                "http://site.example:8080",
                "https://www.site.example",
                "https://cdn.a.site.example",
            ] {
                network.missed(now, miss(&silent(server), Some(JobId::new())));
                assert!(!network.is_down(), "{server}");
            }
        }
        // Another one, but the first is long ago.
        let later = start + SECOND * 29 + TOGETHER + SECOND;
        network.missed(later, miss(&silent("https://other.example"), None));
        assert!(!network.is_down());
        // Something has answered since then.
        network.answered();
        network.missed(later, miss(&silent("https://site.example"), None));
        assert!(!network.is_down());
        assert_eq!(network.take_waiting(), []);

        network.missed(
            later + TOGETHER,
            miss(&silent("https://other.example"), None),
        );
        assert!(network.is_down());
    }

    #[test]
    fn a_refusal_says_less_than_silence() {
        let (mut network, now) = network();
        network.missed(now, miss(&refusing("http://a.example"), None));
        network.missed(now, miss(&refusing("http://b.example"), None));
        network.missed(now, miss(&refusing("http://b.example"), None));
        assert!(!network.is_down());
        network.missed(now, miss(&silent("http://b.example"), None));
        assert!(!network.is_down(), "one says nothing, one refuses");
        network.missed(now, miss(&refusing("http://c.example"), None));
        assert!(network.is_down());
    }

    #[test]
    fn a_host_that_is_gone_when_the_network_is_back_proves_nothing_alone() {
        let (mut network, now) = network();
        let gone = ["http://a.example", "http://b.example", "http://c.example"];
        for server in gone {
            let server = silent(server);
            let miss = Miss {
                is_doubtful: true,
                ..miss(&server, Some(JobId::new()))
            };
            network.missed(now, miss);
        }
        assert!(!network.is_down());
        // But with another one it does, and then all of them wait.
        network.missed(now, miss(&silent("http://d.example"), Some(JobId::new())));
        assert!(network.is_down());
        assert_eq!(network.take_waiting().len(), 4);
    }

    #[test]
    fn those_that_failed_for_it_are_named_once() {
        let (mut network, now) = network();
        let ids: Vec<JobId> = (0..4).map(|_| JobId::new()).collect();
        network.missed(now, miss(&silent("http://a.example"), Some(ids[0])));
        network.missed(now, miss(&silent("http://a.example"), Some(ids[1])));
        assert_eq!(network.take_waiting(), []);
        network.missed(now, miss(&silent("http://b.example"), Some(ids[2])));
        let mut waiting = network.take_waiting();
        waiting.sort_by_key(|id| ids.iter().position(|i| i == id));
        assert_eq!(waiting, ids[..3]);
        assert_eq!(network.take_waiting(), []);
        network.missed(now, miss(&refusing("http://b.example"), Some(ids[3])));
        assert_eq!(network.take_waiting(), ids[3..]);
        network.answered();
        assert!(!network.is_down());
        assert_eq!(network.take_waiting(), []);
    }

    #[test]
    fn the_looks_take_turns_and_grow_rare() {
        let (mut network, start) = network();
        let servers = ["http://a.example", "http://b.example"].map(String::from);
        assert_eq!(network.whom_to_ask(start, &servers), None, "all is well");
        for server in &servers {
            network.missed(start, miss(&silent(server), None));
        }
        let mut now = start;
        let mut asked = Vec::new();
        for pause in [5, 5, 10, 20, 40, 60, 60] {
            let due = now + SECOND * pause;
            assert_eq!(network.whom_to_ask(due - SECOND / 10, &servers), None);
            asked.push(network.whom_to_ask(due, &servers).unwrap());
            // One at a time, however long it takes.
            now = due + SECOND * 8;
            assert_eq!(network.whom_to_ask(now, &servers), None);
            network.looked(now, false);
            assert!(network.is_down());
        }
        let turns = servers.iter().cycle().cloned();
        assert_eq!(asked, turns.take(7).collect::<Vec<_>>());

        // The user wants a third one. It is asked at once, and then the first
        // two have their turns again, with the pauses from the beginning.
        let more = [&servers[..], &["http://c.example".into()]].concat();
        network.hurry(now, more[2].clone());
        assert_eq!(network.whom_to_ask(now, &more), Some(more[2].clone()));
        network.looked(now, false);
        now += SECOND * 5;
        assert_eq!(network.whom_to_ask(now, &more), Some(more[1].clone()));
        // One who is in a hurry during a look does not wait after it.
        network.hurry(now, more[0].clone());
        network.looked(now, false);
        assert_eq!(network.whom_to_ask(now, &more), Some(more[0].clone()));
        network.looked(now, true);
        assert!(!network.is_down());
        assert_eq!(network.whom_to_ask(now + LONGEST_PAUSE, &more), None);
    }

    #[test]
    fn a_server_that_nobody_has_tried_is_asked_first() {
        let (mut network, start) = network();
        let [a, b, c, good] = ["a", "b", "c", "good"].map(|name| format!("http://{name}.example"));
        network.missed(start, miss(&silent(&b), None));
        network.missed(start + SECOND, miss(&silent(&a), None));
        assert!(network.is_down());
        // One that was still running fails later.
        network.missed(start + SECOND * 2, miss(&silent(&c), None));
        // In the order of the queue.
        let servers = [a.clone(), b.clone(), c.clone(), good.clone()];
        let mut now = start;
        let asked = [good, b, a, c].map(|server| {
            now += LONGEST_PAUSE;
            let asked = network.whom_to_ask(now, &servers);
            network.looked(now, false);
            (asked, Some(server))
        });
        for (asked, wanted) in asked {
            assert_eq!(asked, wanted);
        }
    }

    #[test]
    fn only_a_server_that_somebody_waits_for_is_asked() {
        let (mut network, now) = network();
        network.missed(now, miss(&silent("http://a.example"), None));
        network.missed(now, miss(&silent("http://b.example"), None));
        network.hurry(now, "http://a.example".into());
        assert_eq!(network.whom_to_ask(now, &[]), None);
        let only = ["http://c.example".to_owned()];
        assert_eq!(network.whom_to_ask(now, &only), Some(only[0].clone()));
    }

    #[test]
    fn what_counts_as_one_host() {
        for (server, host) in [
            ("https://a.b.site.example", "site.example"),
            ("http://site.example.:81", "site.example"),
            ("http://nas:5000", "nas"),
            ("http://192.168.1.7:5000", "192.168.1.7"),
            ("http://127.0.0.1:81", "127.0.0.1:81"),
            ("http://127.0.0.1", "127.0.0.1:80"),
            ("https://[::1]", "[::1]:443"),
            ("https://[2001:db8::1]:8443", "[2001:db8::1]"),
        ] {
            assert_eq!(host_of(server), host);
        }
    }
}
