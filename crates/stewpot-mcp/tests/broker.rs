//! Broker tests: shared instances, multiplexing, reference counts, idle shutdown,
//! crash restarts, per-session instances and owner isolation.

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use serde_json::json;
use stewpot_core::interfaces::{McpConnector, ServerNotice};
use stewpot_core::tool::{Tool, ToolError};
use stewpot_mcp::{BrokerConfig, BrokerEvent, ClientOptions, McpBroker};
use stewpot_protocol::{McpServerInfo, SessionId};
use tokio::sync::broadcast;

fn sid(s: &str) -> SessionId {
    SessionId(s.into())
}

fn config() -> BrokerConfig {
    BrokerConfig {
        idle_timeout: Duration::from_secs(60),
        restart_initial_backoff: Duration::from_millis(300),
        client: ClientOptions { discover_timeout: Duration::from_secs(5), ..Default::default() },
        ..Default::default()
    }
}

fn info(broker: &McpBroker, owner: &str, name: &str) -> McpServerInfo {
    broker.list(owner).into_iter().find(|i| i.name == name).unwrap_or_else(|| panic!("no server {name}"))
}

async fn next_event<F: Fn(&BrokerEvent) -> bool>(rx: &mut broadcast::Receiver<BrokerEvent>, f: F) -> BrokerEvent {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match rx.recv().await {
                Ok(e) if f(&e) => return e,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(e) => panic!("event channel: {e}"),
            }
        }
    })
    .await
    .expect("event in time")
}

#[tokio::test]
async fn two_sessions_share_one_instance_and_get_their_own_results() {
    let broker = McpBroker::new(config());
    let spec = fake_spec("fake", &[]);
    let a = broker.connect(&spec, &Default::default(), &sid("a"), "alice").await.unwrap();
    let b = broker.connect(&spec, &Default::default(), &sid("b"), "alice").await.unwrap();

    let i = info(&broker, "alice", "fake");
    assert_eq!((i.instance.as_str(), i.state.as_str(), i.sessions, i.scope.as_str()), ("shared", "running", 2, "user"));
    assert_eq!(broker.list("alice").len(), 1);
    assert_eq!(pid_of(&a, "fake").await, pid_of(&b, "fake").await);

    // A slow call from A and a fast call from B: B's reply arrives first on the
    // shared connection, and each goes back to its own caller.
    let echo_a = find(&a, "mcp.fake.echo").clone();
    let echo_b = find(&b, "mcp.fake.echo").clone();
    let slow = tokio::spawn(async move { run(&echo_a, json!({"text": "from-a", "delay_ms": 400})).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let started = Instant::now();
    assert_eq!(run(&echo_b, json!({"text": "from-b"})).await, "from-b");
    assert!(started.elapsed() < Duration::from_millis(350), "B waited behind A");
    assert_eq!(slow.await.unwrap(), "from-a");

    // Many interleaved calls from both sessions.
    let mut handles = Vec::new();
    for n in 0..24u64 {
        let tool: Arc<dyn Tool> = if n % 2 == 0 { find(&a, "mcp.fake.echo").clone() } else { find(&b, "mcp.fake.echo").clone() };
        handles.push(tokio::spawn(async move {
            let text = format!("call-{n}");
            (text.clone(), run(&tool, json!({"text": text, "delay_ms": (24 - n) * 5})).await)
        }));
    }
    for h in handles {
        let (sent, got) = h.await.unwrap();
        assert_eq!(sent, got);
    }
    broker.shutdown().await;
}

#[tokio::test]
async fn refcount_and_idle_shutdown() {
    let broker = McpBroker::new(BrokerConfig { idle_timeout: Duration::from_millis(300), ..config() });
    let mut events = broker.subscribe();
    let spec = fake_spec("fake", &[]);
    let a = broker.connect(&spec, &Default::default(), &sid("a"), "alice").await.unwrap();
    // Same session twice: two references, one session.
    let _a2 = broker.connect(&spec, &Default::default(), &sid("a"), "alice").await.unwrap();
    let b = broker.connect(&spec, &Default::default(), &sid("b"), "alice").await.unwrap();
    assert_eq!(info(&broker, "alice", "fake").sessions, 2);
    let first_pid = pid_of(&a, "fake").await;

    broker.detach(&sid("a")).await;
    assert_eq!(info(&broker, "alice", "fake").sessions, 1);
    // A detached session's tools are refused.
    let e = find(&a, "mcp.fake.echo").run(json!({"text": "x"}), ctx()).await.unwrap_err();
    assert!(matches!(e, ToolError::Failed(ref m) if m.contains("not attached")), "{e:?}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(info(&broker, "alice", "fake").state, "running");
    assert_eq!(run(find(&b, "mcp.fake.echo"), json!({"text": "still"})).await, "still");

    // Last session leaves: still running during the idle period, then stopped.
    broker.detach(&sid("b")).await;
    let i = info(&broker, "alice", "fake");
    assert_eq!((i.state.as_str(), i.sessions), ("running", 0));
    let e = next_event(&mut events, |e| matches!(e, BrokerEvent::Stopped { .. })).await;
    assert!(matches!(e, BrokerEvent::Stopped { ref reason, .. } if reason == "idle"));
    assert_eq!(info(&broker, "alice", "fake").state, "stopped");

    // Next use starts it again.
    let c = broker.connect(&spec, &Default::default(), &sid("c"), "alice").await.unwrap();
    assert_eq!(info(&broker, "alice", "fake").state, "running");
    assert_ne!(pid_of(&c, "fake").await, first_pid);

    // Reattaching within the idle period keeps the same instance.
    let pid = pid_of(&c, "fake").await;
    broker.detach(&sid("c")).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let d = broker.connect(&spec, &Default::default(), &sid("d"), "alice").await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(info(&broker, "alice", "fake").state, "running");
    assert_eq!(pid_of(&d, "fake").await, pid);
    broker.shutdown().await;
}

#[tokio::test]
async fn crashed_server_is_marked_and_restarted() {
    let broker = McpBroker::new(config());
    let mut events = broker.subscribe();
    let spec = fake_spec("fake", &[]);
    let a = broker.connect(&spec, &Default::default(), &sid("a"), "alice").await.unwrap();
    let b = broker.connect(&spec, &Default::default(), &sid("b"), "alice").await.unwrap();
    let pid = pid_of(&a, "fake").await;

    let e = find(&a, "mcp.fake.echo").run(json!({"crash": true}), ctx()).await.unwrap_err();
    assert!(matches!(e, ToolError::Failed(ref m) if m.contains("closed")), "{e:?}");

    let crashed = next_event(&mut events, |e| matches!(e, BrokerEvent::Crashed { .. })).await;
    let BrokerEvent::Crashed { mut sessions, reason, server, .. } = crashed else { unreachable!() };
    sessions.sort();
    assert_eq!(sessions, vec![sid("a"), sid("b")], "every session using it is told");
    assert_eq!(server, "fake");
    assert!(reason.contains("exited"), "{reason}");
    assert_eq!(info(&broker, "alice", "fake").state, "failed");

    // During the backoff, calls are refused with a clear reason.
    let e = find(&b, "mcp.fake.echo").run(json!({"text": "x"}), ctx()).await.unwrap_err();
    assert!(matches!(e, ToolError::Failed(ref m) if m.contains("restarting")), "{e:?}");

    next_event(&mut events, |e| matches!(e, BrokerEvent::Restarted { .. })).await;
    assert_eq!(info(&broker, "alice", "fake").state, "running");
    assert_ne!(pid_of(&b, "fake").await, pid);
    assert_eq!(run(find(&a, "mcp.fake.echo"), json!({"text": "again"})).await, "again");
    broker.shutdown().await;
}

#[tokio::test]
async fn per_session_instances_are_separate_processes() {
    let broker = McpBroker::new(config());
    let spec = stewpot_protocol::McpServerSpec { instance: "per_session".into(), ..fake_spec("solo", &[]) };
    let a = broker.connect(&spec, &Default::default(), &sid("a"), "alice").await.unwrap();
    let b = broker.connect(&spec, &Default::default(), &sid("b"), "alice").await.unwrap();
    assert_ne!(pid_of(&a, "solo").await, pid_of(&b, "solo").await);
    let list = broker.list("alice");
    assert_eq!(list.len(), 2);
    assert!(list.iter().all(|i| i.instance == "per_session" && i.sessions == 1 && i.scope == "session"));

    broker.detach(&sid("a")).await;
    assert_eq!(broker.list("alice").len(), 1);
    assert_eq!(run(find(&b, "mcp.solo.echo"), json!({"text": "b"})).await, "b");

    // A shared spec mentioning ${workspace} also runs per session (MCP-28).
    let ws = fake_spec("ws", &["--root=${workspace}"]);
    let c = broker.connect(&ws, &Default::default(), &sid("c"), "alice").await.unwrap();
    let d = broker.connect(&ws, &Default::default(), &sid("d"), "alice").await.unwrap();
    assert_ne!(pid_of(&c, "ws").await, pid_of(&d, "ws").await);
    assert!(broker.list("alice").iter().filter(|i| i.name == "ws").all(|i| i.instance == "per_session"));
    broker.shutdown().await;
}

#[tokio::test]
async fn owners_and_configurations_are_isolated() {
    let broker = McpBroker::new(config());
    let spec = fake_spec("fake", &[]);
    let alice = broker.connect(&spec, &Default::default(), &sid("a"), "alice").await.unwrap();
    let bob = broker.connect(&spec, &Default::default(), &sid("b"), "bob").await.unwrap();
    assert_ne!(pid_of(&alice, "fake").await, pid_of(&bob, "fake").await);
    assert_eq!(broker.list("alice").len(), 1);
    assert_eq!(broker.list("alice")[0].sessions, 1);
    assert_eq!(broker.list("bob").len(), 1);
    assert!(broker.list("mallory").is_empty());
    // For a client that is limited to some sessions there are no others.
    assert!(broker.list_of("alice", Some(&[sid("other")])).is_empty() && broker.list_of("alice", Some(&[])).is_empty());
    let again = broker.connect(&spec, &Default::default(), &sid("a3"), "alice").await.unwrap();
    assert_eq!((again.is_empty(), broker.list("alice")[0].sessions, broker.list_of("alice", Some(&[sid("a")]))[0].sessions), (false, 2, 1));
    broker.detach_session(&sid("a3")).await;

    // Different credentials (env) for the same owner: a separate instance.
    let mut other = spec.clone();
    other.env.insert("TOKEN".into(), "different".into());
    let alice2 = broker.connect(&other, &Default::default(), &sid("a2"), "alice").await.unwrap();
    assert_ne!(pid_of(&alice, "fake").await, pid_of(&alice2, "fake").await);
    assert_eq!(broker.list("alice").len(), 2);

    // Trust and tool filters are per session and do not split the instance.
    let filtered = stewpot_protocol::McpServerSpec { trust: "trusted".into(), enabled_tools: vec!["echo".into(), "stats".into()], ..spec };
    let alice3 = broker.connect(&filtered, &Default::default(), &sid("a3"), "alice").await.unwrap();
    assert_eq!(alice3.len(), 2);
    assert_eq!(pid_of(&alice3, "fake").await, pid_of(&alice, "fake").await);
    assert_eq!(find(&alice3, "mcp.fake.echo").spec().capabilities.effect, stewpot_protocol::Effect::ReadOnly);
    assert_eq!(find(&alice, "mcp.fake.echo").spec().capabilities.effect, stewpot_protocol::Effect::Mutating);
    broker.shutdown().await;
}

#[tokio::test]
async fn concurrency_limit_queues_calls() {
    let broker = McpBroker::new(BrokerConfig { max_concurrency: 1, ..config() });
    let spec = fake_spec("fake", &[]);
    let a = broker.connect(&spec, &Default::default(), &sid("a"), "alice").await.unwrap();
    let b = broker.connect(&spec, &Default::default(), &sid("b"), "alice").await.unwrap();
    let ta = find(&a, "mcp.fake.echo").clone();
    let tb = find(&b, "mcp.fake.echo").clone();
    let start = Instant::now();
    let (ra, rb) = tokio::join!(
        run(&ta, json!({"text": "a", "delay_ms": 300})),
        run(&tb, json!({"text": "b", "delay_ms": 300}))
    );
    assert_eq!((ra.as_str(), rb.as_str()), ("a", "b"));
    assert!(start.elapsed() >= Duration::from_millis(590), "calls ran concurrently despite the limit");
    broker.shutdown().await;
}

#[tokio::test]
async fn failed_start_is_listed() {
    let broker = McpBroker::new(config());
    let mut spec = fake_spec("broken", &[]);
    spec.command = Some("/nonexistent/stewpot-mcp-no-such-server".into());
    assert!(broker.connect(&spec, &Default::default(), &sid("a"), "alice").await.is_err());
    let i = info(&broker, "alice", "broken");
    assert_eq!((i.state.as_str(), i.sessions), ("failed", 0));

    let bad = stewpot_protocol::McpServerSpec { instance: "sometimes".into(), ..fake_spec("bad", &[]) };
    assert!(broker.connect(&bad, &Default::default(), &sid("a"), "alice").await.is_err());
}

type Notice = (Vec<String>, String, ServerNotice);

/// What the sessions are told, in order.
#[derive(Clone, Default)]
struct Told(Arc<Mutex<Vec<Notice>>>);

impl Told {
    fn by(broker: &McpBroker) -> Self {
        let told = Told::default();
        let to = told.clone();
        broker.watch(Arc::new(move |sessions, server, notice| to.0.lock().unwrap().push((sessions.iter().map(|s| s.0.clone()).collect(), server.into(), notice.clone()))));
        told
    }

    /// The next notice after the first `n`.
    async fn next(&self, n: usize) -> Notice {
        for _ in 0..500 {
            if let Some(t) = self.0.lock().unwrap().get(n) {
                return t.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("nothing was told after {:?}", self.0.lock().unwrap());
    }
}

fn why(n: &ServerNotice) -> &str {
    match n {
        ServerNotice::Ended { reason, .. } => reason,
        ServerNotice::Runs => panic!("it runs"),
    }
}

#[tokio::test]
async fn sessions_hear_of_a_crash_and_when_it_runs_again() {
    let broker = McpBroker::new(config());
    let told = Told::by(&broker);
    let spec = fake_spec("fake", &[]);
    let a = broker.connect(&spec, &Default::default(), &sid("a"), "alice").await.unwrap();
    let _b = broker.connect(&spec, &Default::default(), &sid("b"), "alice").await.unwrap();
    let _c = broker.connect(&spec, &Default::default(), &sid("c"), "bob").await.unwrap();
    // The start of the one of each owner.
    assert_eq!((told.next(0).await.2, told.next(1).await.2), (ServerNotice::Runs, ServerNotice::Runs));
    let _ = find(&a, "mcp.fake.echo").run(json!({"crash": true}), ctx()).await;
    let (sessions, server, notice) = told.next(2).await;
    assert_eq!((sessions, server.as_str()), (vec!["a".to_string(), "b".into()], "fake"), "those that use it, and not others");
    assert!(matches!(notice, ServerNotice::Ended { ref reason, restarting: true } if reason.contains("exited")), "{notice:?}");
    assert_eq!(told.next(3).await, (vec!["a".into(), "b".into()], "fake".into(), ServerNotice::Runs));
    broker.shutdown().await;
}

// Its server is a shell script.
#[cfg(unix)]
#[tokio::test]
async fn a_server_that_cannot_be_started_again_is_told_and_so_is_its_return() {
    let dir = tempfile::tempdir().unwrap();
    let broken = dir.path().join("broken");
    let broker = McpBroker::new(BrokerConfig { restart_initial_backoff: Duration::from_millis(20), max_restart_attempts: 2, ..config() });
    let told = Told::by(&broker);
    let script = format!("test -e '{}' && exit 7; exec '{}'", broken.display(), FAKE);
    let spec = stewpot_protocol::McpServerSpec { command: Some("/bin/sh".into()), args: vec!["-c".into(), script], ..fake_spec("fake", &[]) };
    let tools = broker.connect(&spec, &Default::default(), &sid("a"), "alice").await.unwrap();
    std::fs::write(&broken, "").unwrap();
    let echo = find(&tools, "mcp.fake.echo");
    let _ = echo.run(json!({"crash": true}), ctx()).await;
    assert!(matches!(told.next(1).await.2, ServerNotice::Ended { restarting: true, .. }));
    assert!(matches!(told.next(2).await.2, ServerNotice::Ended { restarting: false, .. }), "not each try, only the last");
    std::fs::remove_file(&broken).unwrap();
    assert_eq!(run(echo, json!({"text": "again"})).await, "again");
    assert_eq!(told.next(3).await.2, ServerNotice::Runs, "somebody used it");
    broker.shutdown().await;
}

#[tokio::test]
async fn a_server_that_does_not_answer_is_ended_and_started_again() {
    // It finds out by itself, or because a call takes too long.
    for by_itself in [true, false] {
        let every = if by_itself { Duration::from_millis(100) } else { Duration::from_secs(600) };
        let client = ClientOptions { request_timeout: Duration::from_secs(2), ..config().client };
        let broker = McpBroker::new(BrokerConfig { check_every: every, answer_within: Duration::from_millis(1500), finish_within: Duration::from_millis(500), restart_initial_backoff: Duration::from_millis(20), client, ..config() });
        let told = Told::by(&broker);
        let tools = broker.connect(&fake_spec("fake", &[]), &Default::default(), &sid("a"), "alice").await.unwrap();
        let pid = pid_of(&tools, "fake").await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(told.0.lock().unwrap().len(), 1, "one that answers is let alone");
        assert_eq!(run(find(&tools, "mcp.fake.echo"), json!({"then_hangs_ms": 60_000})).await, "hangs");
        if !by_itself {
            let e = find(&tools, "mcp.fake.echo").run(json!({"text": "x"}), ctx()).await.unwrap_err();
            assert!(matches!(e, ToolError::Failed(ref m) if m.contains("timed out")) || matches!(e, ToolError::Timeout), "{e:?}");
        }
        assert_eq!(why(&told.next(1).await.2), "it stopped answering");
        assert_eq!(told.next(2).await.2, ServerNotice::Runs);
        assert_ne!(pid_of(&tools, "fake").await, pid);
        broker.shutdown().await;
    }
}

#[tokio::test]
async fn a_server_at_work_is_not_taken_for_one_that_hangs() {
    let broker = McpBroker::new(BrokerConfig { check_every: Duration::from_millis(50), answer_within: Duration::from_millis(100), ..config() });
    let told = Told::by(&broker);
    let tools = broker.connect(&fake_spec("fake", &[]), &Default::default(), &sid("a"), "alice").await.unwrap();
    // It does one thing at a time, and does not answer anything else meanwhile.
    assert_eq!(run(find(&tools, "mcp.fake.echo"), json!({"text": "at last", "busy_ms": 1000})).await, "at last");
    assert_eq!(told.0.lock().unwrap().len(), 1);
    broker.shutdown().await;
}

/// It may still be at work on a call that nobody waits for any more.
#[tokio::test]
async fn a_server_may_finish_what_nobody_waits_for() {
    let client = ClientOptions { request_timeout: Duration::from_millis(300), ..config().client };
    let broker = McpBroker::new(BrokerConfig { check_every: Duration::from_millis(50), answer_within: Duration::from_millis(100), client, ..config() });
    let told = Told::by(&broker);
    let tools = broker.connect(&fake_spec("fake", &[]), &Default::default(), &sid("a"), "alice").await.unwrap();
    let pid = pid_of(&tools, "fake").await;
    assert!(find(&tools, "mcp.fake.echo").run(json!({"text": "x", "busy_ms": 1500}), ctx()).await.is_err());
    tokio::time::sleep(Duration::from_millis(1800)).await;
    assert_eq!(pid_of(&tools, "fake").await, pid);
    assert_eq!(told.0.lock().unwrap().len(), 1);
    broker.shutdown().await;
}

/// Some do not know the question, and say nothing. They work all the same.
#[tokio::test]
async fn a_server_that_never_answers_a_ping_is_let_alone() {
    let broker = McpBroker::new(BrokerConfig { check_every: Duration::from_millis(50), answer_within: Duration::from_millis(100), ..config() });
    let told = Told::by(&broker);
    let tools = broker.connect(&fake_spec("fake", &["--no-ping"]), &Default::default(), &sid("a"), "alice").await.unwrap();
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(run(find(&tools, "mcp.fake.echo"), json!({"text": "here"})).await, "here");
    assert_eq!(told.0.lock().unwrap().len(), 1);
    broker.shutdown().await;
}

/// Nor does one hold up its own end that writes without end and reads nothing, however often it is called.
#[tokio::test]
async fn a_server_that_reads_nothing_is_ended_while_an_agent_tries_again() {
    let client = ClientOptions { request_timeout: Duration::from_millis(400), ..config().client };
    let broker = McpBroker::new(BrokerConfig { check_every: Duration::from_secs(600), answer_within: Duration::from_millis(500), finish_within: Duration::from_millis(1000), restart_initial_backoff: Duration::from_millis(20), client, ..config() });
    let told = Told::by(&broker);
    let tools = broker.connect(&fake_spec("fake", &[]), &Default::default(), &sid("a"), "alice").await.unwrap();
    let pid = pid_of(&tools, "fake").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let _ = find(&tools, "mcp.fake.echo").run(json!({"floods": true}), ctx()).await;
    let again = async {
        while told.0.lock().unwrap().len() < 2 {
            let _ = find(&tools, "mcp.fake.echo").run(json!({"text": "x"}), ctx()).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(15), again).await.expect("trying again keeps it alive");
    assert_eq!(why(&told.next(1).await.2), "it stopped answering");
    assert_eq!(told.next(2).await.2, ServerNotice::Runs);
    assert!(!std::process::Command::new("kill").args(["-0", &pid.to_string()]).output().unwrap().status.success(), "the old one is gone");
    broker.shutdown().await;
}

/// One that closed its input answers nothing any more, though its process runs.
#[cfg(unix)]
#[tokio::test]
async fn a_server_that_takes_no_more_requests_is_started_again() {
    let broker = McpBroker::new(BrokerConfig { check_every: Duration::from_secs(600), restart_initial_backoff: Duration::from_millis(20), ..config() });
    let told = Told::by(&broker);
    let tools = broker.connect(&fake_spec("fake", &[]), &Default::default(), &sid("a"), "alice").await.unwrap();
    assert_eq!(run(find(&tools, "mcp.fake.echo"), json!({"deaf": true})).await, "deaf");
    assert!(find(&tools, "mcp.fake.echo").run(json!({"text": "x"}), ctx()).await.is_err());
    assert_eq!(why(&told.next(1).await.2), "it takes no more requests");
    assert_eq!(told.next(2).await.2, ServerNotice::Runs);
    broker.shutdown().await;
}

/// An answer to one call does not mean that it is done with another that nobody waits for.
#[tokio::test]
async fn an_answer_does_not_end_the_time_to_finish_something_else() {
    let broker = McpBroker::new(BrokerConfig { check_every: Duration::from_millis(50), answer_within: Duration::from_millis(100), ..config() });
    let told = Told::by(&broker);
    let tools = broker.connect(&fake_spec("fake", &[]), &Default::default(), &sid("a"), "alice").await.unwrap();
    let pid = pid_of(&tools, "fake").await;
    let echo = find(&tools, "mcp.fake.echo");
    let first = run(echo, json!({"text": "first", "busy_ms": 500}));
    let left = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = tokio::time::timeout(Duration::from_millis(100), echo.run(json!({"text": "x", "busy_ms": 1200}), ctx())).await;
    };
    assert_eq!(tokio::join!(first, left).0, "first");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(pid_of(&tools, "fake").await, pid);
    assert_eq!(told.0.lock().unwrap().len(), 1);
    broker.shutdown().await;
}

/// One that hangs each time is given up, however long it took to notice, also when a call started it.
#[tokio::test]
async fn a_server_that_always_hangs_is_given_up() {
    let broker = McpBroker::new(BrokerConfig {
        check_every: Duration::from_millis(50),
        answer_within: Duration::from_millis(400),
        finish_within: Duration::from_millis(400),
        stable_after: Duration::from_millis(300),
        restart_initial_backoff: Duration::from_millis(20),
        max_restart_attempts: 2,
        ..config()
    });
    let told = Told::by(&broker);
    let tools = broker.connect(&fake_spec("fake", &[]), &Default::default(), &sid("a"), "alice").await.unwrap();
    let over = async {
        while !told.0.lock().unwrap().iter().any(|n| matches!(n.2, ServerNotice::Ended { restarting: false, .. })) {
            let _ = tokio::time::timeout(Duration::from_millis(500), find(&tools, "mcp.fake.echo").run(json!({"then_hangs_ms": 60_000}), ctx())).await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(25), over).await.expect("it is started again and again");
    broker.shutdown().await;
}

#[tokio::test]
async fn a_server_elsewhere_that_is_gone_is_told_after_a_call() {
    let mock = mock_http(HttpMode::default()).await;
    let broker = McpBroker::new(BrokerConfig { check_every: Duration::from_millis(50), ..config() });
    let told = Told::by(&broker);
    let tools = broker.connect(&http_spec("web", &mock.url), &Default::default(), &sid("a"), "alice").await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(mock.rpc("ping").is_empty(), "it is not asked again and again");
    mock.server.abort();
    let _ = find(&tools, "mcp.web.echo").run(json!({"text": "x"}), ctx()).await.unwrap_err();
    let (_, server, notice) = told.next(1).await;
    assert!(server == "web" && why(&notice).starts_with("it cannot be reached"), "{notice:?}");
    broker.shutdown().await;
}
