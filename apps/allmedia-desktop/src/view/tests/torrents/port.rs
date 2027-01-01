//! Another program has the port that the settings name.

use super::{super::settings as desk, *};
use crate::settings::Row;

#[gpui::test]
fn a_taken_port_is_told_and_the_download_works(cx: &mut TestAppContext) {
    let ground = Ground::new("torrent-port-taken");
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let wanted = other.local_addr().unwrap().port();
    let mut config = desk::config(&ground);
    stay_here(&mut config);
    // The one in the settings.
    config.torrents.port = None;
    let mut desk = desk::start(ground, config, cx);
    let core = desk.screen.core();
    wait_for(
        core.change_setting(Change::TorrentPort(Some(wanted))),
        PATIENCE,
    )
    .unwrap()
    .unwrap();
    let facts = |desk: &mut desk::Desk| {
        let pane = desk.open_at(Row::TorrentPort);
        let fact = pane.view.read_with(&pane.cx, |view, _| view.port_fact());
        fact.map(|fact| fact.to_string())
    };

    let screen = &mut desk.screen;
    let torrent = Torrent::three("port");
    let seeder = Seeder::new(screen, &[&torrent]);
    let file = write(screen, "x.torrent", &torrent.bytes_with(seeder.address));
    screen.drop_files(&[file]);
    let id = screen.until_row();
    screen.until_files();
    screen.keys("enter");
    screen.until_state(id, "Seeding");
    let downloads = screen.folders.0.downloads.clone();
    assert_eq!(torrent.found_in(&downloads), [0, 1, 2]);

    let details = wait_for(core.torrent(id), PATIENCE).unwrap().unwrap();
    let used = details.listens_at.unwrap().port();
    assert_ne!(used, wanted);
    let end = Instant::now() + PATIENCE;
    let told = loop {
        if let Some(fact) = facts(&mut desk) {
            break fact;
        }
        assert!(Instant::now() < end, "nothing is said of the port");
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(
        told,
        format!("Port {wanted} is in use. This run uses {used}.")
    );
    // What the user wants stays.
    assert_eq!(desk.settings().torrent_port, Some(wanted));
    drop(other);
}
