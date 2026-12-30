//! Run it once, and it is the app. Run it again with links, and it hands them
//! to the first one:
//!
//! ```text
//! cargo run -p allmedia-ipc --example hand-over
//! cargo run -p allmedia-ipc --example hand-over -- https://example.com/file.zip
//! ```
//!
//! The data folder is `ALLMEDIA_DATA_DIR`, or one under `target/`.

use std::{env, error::Error, path::PathBuf, time::Duration};

use allmedia_ipc::{Claim, Endpoint, Event, Reply, Request, claim};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let data = env::var_os("ALLMEDIA_DATA_DIR").map_or_else(
        || {
            PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../target/hand-over"
            ))
        },
        PathBuf::from,
    );
    let links: Vec<String> = env::args().skip(1).collect();

    match claim(&Endpoint::new(&data)?).await? {
        Claim::Primary(mut listener) => {
            println!("This is the app now. Start another one to hand it links.");
            while let Some(event) = listener.next().await {
                match event {
                    Event::Request { request, answer } => {
                        println!("{request:?}");
                        answer.accept();
                    }
                    other => println!("{other:?}"),
                }
            }
        }
        Claim::Secondary(client) => {
            let request = if links.is_empty() {
                Request::Show
            } else {
                Request::add(links)
            };
            match client.send(&request, Duration::from_secs(10)).await? {
                Reply::Accepted => println!("The running app took it."),
                Reply::AcceptedWithout(left_out) => {
                    println!("The running app took the others.");
                    for link in left_out {
                        println!("Not link {}: {}", link.number, link.message);
                    }
                }
                Reply::Refused(refusal) => println!("The running app refused: {}", refusal.message),
            }
        }
    }
    Ok(())
}
