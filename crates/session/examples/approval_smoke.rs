//! Live smoke test for the approval-mode transport against a running Chrome.
//!
//! Enable remote debugging in Chrome (chrome://inspect/#remote-debugging), keep a
//! Teams tab open, then run `cargo run -p session --example approval_smoke` and
//! click Allow when Chrome asks. The example only reads: it checks the port file,
//! attaches to the app tab and evaluates `1+1`. It never closes the browser and
//! never reads account data.

use session::{App, ApprovalTransport, Transport};

#[tokio::main]
async fn main() {
    let transport = ApprovalTransport::new(None);
    if let Err(error) = transport.check().await {
        eprintln!("check failed: {error}");
        std::process::exit(1);
    }
    println!("check: the DevTools server is reachable");
    match transport.open(App::Teams, false).await {
        Ok(None) => println!("open: no Teams tab is open — open one in Chrome and rerun"),
        Ok(Some((control, _))) => match control.evaluate("1+1").await {
            Ok(value) => println!("open: attached to the app tab, 1+1 = {value}"),
            Err(error) => {
                eprintln!("evaluate failed: {error}");
                std::process::exit(1);
            }
        },
        Err(error) => {
            eprintln!("open failed: {error}");
            std::process::exit(1);
        }
    }
}
