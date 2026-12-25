//! How far this computer's clocks are from UTC.
//!
//! The standard library knows no time zones, and asking the system for one
//! takes a crate or unsafe code. SQLite is here already and asks the system
//! itself, on all three of them.

use rusqlite::Connection;

thread_local! {
    /// A connection without a file, for the question alone. The answer comes
    /// at once, so it needs no thread of its own as the store does.
    static CLOCK: Option<Connection> = Connection::open_in_memory().ok();
}

/// The seconds that local clocks are ahead of UTC at a moment, given in Unix
/// seconds. Summer time counts at the moments that have it, whether it is
/// summer now or not. `None` if the system can't say.
pub fn local_offset(at: i64) -> Option<i32> {
    CLOCK.with(|clock| {
        clock
            .as_ref()?
            .query_row(
                "SELECT CAST(strftime('%s', ?1, 'unixepoch', 'localtime') AS INTEGER) - ?1",
                [at],
                |row| row.get(0),
            )
            .ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moment_out_of_the_calendar_has_no_offset() {
        assert!(local_offset(1_798_761_600).is_some());
        assert_eq!(local_offset(i64::MAX), None);
        assert_eq!(local_offset(i64::MIN), None);
    }

    /// A process reads its time zone once, so each one is asked for in a
    /// process of its own: this test again, with the zone set.
    #[cfg(unix)]
    #[test]
    fn the_offset_is_the_time_zones_at_that_moment() {
        use std::{env, process::Command};

        const ASKED: &str = "ALLMEDIA_TEST_OFFSETS";
        // 1 January and 1 July 2026.
        let (winter, summer) = (1_767_225_600, 1_782_864_000);
        if env::var_os(ASKED).is_some() {
            println!(
                "offsets {:?} {:?}",
                local_offset(winter),
                local_offset(summer)
            );
            return;
        }
        let name = "local_time::tests::the_offset_is_the_time_zones_at_that_moment";
        for (zone, in_winter, in_summer) in [
            ("UTC", 0, 0),
            // Rules in the name itself, so no list of zones is needed.
            ("EST5EDT,M3.2.0,M11.1.0", -18_000, -14_400),
            ("IST-5:30", 19_800, 19_800),
        ] {
            let asked = Command::new(env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env(ASKED, "1")
                .env("TZ", zone)
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&asked.stdout);
            let expected = format!("offsets {:?} {:?}", Some(in_winter), Some(in_summer));
            assert!(said.contains(&expected), "{zone}: {said}");
        }
    }
}
