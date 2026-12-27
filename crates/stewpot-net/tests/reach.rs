//! What the settings say about hosts, for requests of Stewpot itself. A program of its own, as the
//! settings hold for a whole one.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use stewpot_net::{follow, send, Failed};

/// Answers everything with `answer`, and counts.
fn server(answer: String) -> (u16, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let (port, seen) = (l.local_addr().unwrap().port(), Arc::new(AtomicUsize::new(0)));
    let count = seen.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let mut s = s.unwrap();
            count.fetch_add(1, Ordering::SeqCst);
            let _ = s.read(&mut [0; 4096]);
            let _ = s.write_all(answer.as_bytes());
        }
    });
    (port, seen)
}

#[tokio::test]
async fn names_addresses_and_redirects_are_judged() {
    let dir = tempfile::tempdir().unwrap();
    let hold = |text: &str| {
        std::fs::write(dir.path().join("config.toml"), text).unwrap();
        stewpot_core::reach::follow(dir.path(), &Default::default()).unwrap();
    };
    let (end, reached) = server("HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".into());
    let (start, _) = server(format!("HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:{end}/\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"));
    // Without a proxy that the computer of the test may have.
    let client = follow(reqwest::Client::builder().no_proxy()).build().unwrap();
    let ask = |url: String| send(client.get(url));
    let refused = |r: Result<reqwest::Response, Failed>, rule: &str| match r {
        Err(Failed::Refused(r)) => assert!(r.rule.starts_with(rule), "{r:?}"),
        other => panic!("{other:?}"),
    };

    assert!(ask(format!("http://localhost:{start}/")).await.is_ok());
    assert_eq!(reached.swap(0, Ordering::SeqCst), 1);

    // By what the name leads to, in the lookup of the connection.
    hold("[network]\nblock = [\"127.0.0.0/8\", \"::1\"]");
    // Which of its addresses is refused last differs between computers.
    refused(ask(format!("http://localhost:{end}/")).await, "network.block ");
    refused(ask(format!("http://127.0.0.1:{end}/")).await, "network.block 127.0.0.0/8");
    refused(ask(format!("http://2130706433:{end}/")).await, "network.block 127.0.0.0/8");

    // By name, also where a redirect leads. Without a proxy the first name is found by the system.
    hold("[network]\nblock = [\"far.localhost\"]");
    let (away, _) = server(format!("HTTP/1.1 302 Found\r\nlocation: http://FAR.localhost.:{end}/\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"));
    refused(ask(format!("http://127.0.0.1:{away}/")).await, "network.block far.localhost");

    // An address in numbers is never looked up, so only the redirect itself can be judged.
    hold("[network]\nblock = [\"127.0.0.2\"]");
    let (away, _) = server(format!("HTTP/1.1 302 Found\r\nlocation: http://127.0.0.2:{end}/\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"));
    refused(ask(format!("http://127.0.0.1:{away}/")).await, "network.block 127.0.0.2");

    hold("[network]\nonly = [\"good.test\"]");
    refused(ask("https://evil.test/".into()).await, "network.only");
    refused(ask("https://192.0.2.1/".into()).await, "network.only");
    assert_eq!(reached.load(Ordering::SeqCst), 0);

    // Addresses that others or the user name, for short answers and long ones.
    let guarded = |url: String| async move {
        let mut out = vec![];
        for made in [stewpot_net::guarded(&url, true, Duration::from_secs(5)), stewpot_net::guarded_long(&url, true, Duration::from_secs(5))] {
            out.push(match made {
                Err(why) => Err(why),
                Ok((url, client)) => client.get(url).send().await.map(|_| ()).map_err(|e| stewpot_net::cause(&e)),
            });
        }
        out
    };
    for (list, hosts, rule) in [
        ("block = [\"127.0.0.0/8\", \"::1\"]", &["localhost", "127.0.0.1", "2130706433", "0x7f.1", "[::ffff:127.0.0.1]"][..], "network.block, which has "),
        ("block = [\"localhost\"]", &["localhost", "LOCALHOST.", "127.0.0.1", "2130706433"], "network.block, which has localhost"),
        ("only = [\"good.test\"]", &["10.0.0.1", "167772161", "far.test"], "network.only"),
    ] {
        hold(&format!("[network]\n{list}"));
        for host in hosts {
            for r in guarded(format!("http://{host}:{end}/")).await {
                assert!(r.as_ref().is_err_and(|why| why.contains(rule)), "{list} {host}: {r:?}");
            }
        }
    }
    assert_eq!(reached.load(Ordering::SeqCst), 0);
    hold("");
    assert!(guarded(format!("http://localhost:{end}/")).await.iter().all(Result::is_ok));
    assert_eq!(reached.swap(0, Ordering::SeqCst), 2);

    // A file that cannot be read closes everything outside.
    std::fs::write(dir.path().join("config.toml"), "[network").unwrap();
    let _ = stewpot_core::reach::follow(dir.path(), &Default::default());
    assert!(matches!(ask("https://good.test/".into()).await, Err(Failed::Refused(_))));
}
