use super::*;
use crate::agents::tests::recording_engine;
use factory_core::adapter::observer::ObservedState;
use std::sync::atomic::Ordering;

fn seen(handle: &str, state: ObservedState) -> ObservedSession {
    ObservedSession {
        runtime: "stub".into(),
        handle: handle.into(),
        harness: Some("pi".into()),
        state,
        since: None,
        cwd: None,
        programs_in: Vec::new(),
        owner: None,
        hints: None,
    }
}

/// Whether the bus hears of the sessions within a moment.
async fn heard(bus: &mut tokio::sync::broadcast::Receiver<Event>) -> bool {
    let said = async {
        loop {
            if matches!(bus.recv().await, Ok(Event::SessionsObserved { .. })) {
                return;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(3), said)
        .await
        .is_ok()
}

#[tokio::test(start_paused = true)]
async fn a_change_reaches_the_bus_only_while_somebody_looks() {
    let (engine, stub, root) = recording_engine("name: demo\npath: .\nruntime: stub\n");
    *stub.observed.lock().unwrap() = vec![seen("a", ObservedState::Working)];
    let mut bus = engine.shared.bus.subscribe();
    let (_stop, shutdown) = tokio::sync::watch::channel(false);
    tokio::spawn(run(engine.clone(), shutdown));
    while stub.changes.lock().unwrap().is_none() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let tell = stub.changes.lock().unwrap().clone().unwrap();

    tokio::time::sleep(Duration::from_secs(2)).await;
    *stub.observed.lock().unwrap() = vec![seen("a", ObservedState::Idle)];
    tell.send(ObservedChange::Sessions).await.unwrap();
    assert!(!heard(&mut bus).await, "nobody looks");

    engine.l2.sessions.looked(Utc::now());
    tell.send(ObservedChange::Usage("a".into())).await.unwrap();
    assert!(!heard(&mut bus).await, "it is as it was");
    *stub.observed.lock().unwrap() = vec![seen("a", ObservedState::Blocked)];
    tell.send(ObservedChange::Sessions).await.unwrap();
    assert!(heard(&mut bus).await);

    // What nobody told of is seen at the next look by itself.
    *stub.observed.lock().unwrap() = vec![];
    let quiet = tokio::time::timeout(EVERY * 2, async { while !heard(&mut bus).await {} }).await;
    assert!(quiet.is_ok());
    assert_eq!(
        stub.usage_asked.load(Ordering::SeqCst),
        0,
        "looking at them asks none of them anything"
    );
    std::fs::remove_dir_all(root).ok();
}
