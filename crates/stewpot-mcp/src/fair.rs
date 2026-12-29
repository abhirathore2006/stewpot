//! Places at a server that takes only so many calls at once (MCP-29). They go round the sessions that wait, so one
//! with a hundred calls holds up another for no longer than it takes one of them to end.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use stewpot_protocol::SessionId;
use tokio::sync::oneshot;

pub(crate) struct Places {
    st: Mutex<State>,
}

struct State {
    free: usize,
    /// Counts up with every place given.
    turn: u64,
    of: HashMap<SessionId, Share>,
    waiting: Vec<(SessionId, oneshot::Sender<Place>)>,
}

#[derive(Default)]
struct Share {
    running: usize,
    last: u64,
}

/// One call may run while this is held.
pub(crate) struct Place {
    all: Arc<Places>,
    session: SessionId,
}

impl Places {
    pub(crate) fn new(most: usize) -> Arc<Places> {
        Arc::new(Places { st: Mutex::new(State { free: most, turn: 0, of: HashMap::new(), waiting: vec![] }) })
    }

    fn st(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Wait for a place. It is safe to stop waiting at any time.
    pub(crate) async fn get(self: &Arc<Self>, session: &SessionId) -> Place {
        let mine = {
            let mut st = self.st();
            if st.free > 0 {
                st.give(session);
                return Place { all: self.clone(), session: session.clone() };
            }
            let (tx, rx) = oneshot::channel();
            // It waits from now on, so those that come later are not before it, also not when they are new.
            let last = st.turn.saturating_sub(1);
            st.of.entry(session.clone()).or_insert(Share { running: 0, last });
            st.waiting.push((session.clone(), tx));
            rx
        };
        // A sender goes away only after it sent.
        mine.await.unwrap_or_else(|_| unreachable!("a waiting call was forgotten"))
    }
}

impl State {
    fn give(&mut self, session: &SessionId) {
        (self.free, self.turn) = (self.free - 1, self.turn + 1);
        let share = self.of.entry(session.clone()).or_default();
        (share.running, share.last) = (share.running + 1, self.turn);
    }

    /// Whose turn it is: the session with the fewest calls under way, then the one that had to wait longest.
    fn next(&mut self) -> Option<(SessionId, oneshot::Sender<Place>)> {
        self.waiting.retain(|(_, tx)| !tx.is_closed());
        let share = |s: &SessionId| self.of.get(s).map_or((0, 0), |o| (o.running, o.last));
        let at = (0..self.waiting.len()).min_by_key(|i| (share(&self.waiting[*i].0), *i))?;
        Some(self.waiting.remove(at))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let next = {
            let mut st = self.all.st();
            st.free += 1;
            if let Some(share) = st.of.get_mut(&self.session) {
                share.running -= 1;
            }
            let next = st.next();
            match &next {
                Some((s, _)) => st.give(s),
                None => st.of.retain(|_, o| o.running > 0),
            }
            next
        };
        // Without the lock: if nobody waits any more, this place is given up again.
        if let Some((session, tx)) = next {
            let _ = tx.send(Place { all: self.all.clone(), session });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn places_go_round_the_sessions() {
        let all = Places::new(1);
        let (a, b, c) = (SessionId("a".into()), SessionId("b".into()), SessionId("c".into()));
        let first = all.get(&a).await;
        let order = Arc::new(Mutex::new(vec![]));
        let mut calls = tokio::task::JoinSet::new();
        for s in [&a, &a, &a, &a, &b, &b, &c] {
            let (all, order, s) = (all.clone(), order.clone(), s.clone());
            calls.spawn(async move {
                let _place = all.get(&s).await;
                order.lock().unwrap().push(s.0.clone());
                tokio::task::yield_now().await;
            });
            tokio::task::yield_now().await;
        }
        // One that does not wait any more takes no place.
        let gone = tokio::spawn({
            let (all, b) = (all.clone(), b.clone());
            async move { all.get(&b).await }
        });
        tokio::task::yield_now().await;
        gone.abort();
        let _ = gone.await;
        drop(first);
        while calls.join_next().await.is_some() {}
        assert_eq!(order.lock().unwrap().concat(), "bcabaaa");
        let st = all.st();
        assert_eq!((st.free, st.of.len(), st.waiting.len()), (1, 0, 0));
    }

    #[tokio::test]
    async fn new_sessions_do_not_go_before_one_that_waits() {
        let all = Places::new(1);
        let of = |s: &str| SessionId(s.into());
        let (first, a) = (all.get(&of("a")).await, of("a"));
        let mut waits = std::pin::pin!(all.get(&a));
        assert!(futures::poll!(waits.as_mut()).is_pending());
        let (mut now, mut turns) = (first, 0);
        while futures::poll!(waits.as_mut()).is_pending() {
            assert!(turns < 3, "it starves");
            let id = of(&format!("new {turns}"));
            let mut next = std::pin::pin!(all.get(&id));
            assert!(futures::poll!(next.as_mut()).is_pending());
            drop(now);
            let std::task::Poll::Ready(place) = futures::poll!(next.as_mut()) else { return };
            (now, turns) = (place, turns + 1);
        }
    }

    #[tokio::test]
    async fn who_has_fewer_calls_under_way_is_next() {
        let all = Places::new(3);
        let (a, b) = (SessionId("a".into()), SessionId("b".into()));
        let (one, _two, three) = (all.get(&a).await, all.get(&a).await, all.get(&b).await);
        // The other one was there first, and has more under way.
        let (mut of_a, mut of_b) = (Box::pin(all.get(&a)), Box::pin(all.get(&b)));
        assert!(futures::poll!(of_a.as_mut()).is_pending() && futures::poll!(of_b.as_mut()).is_pending());
        drop(three);
        let got = futures::poll!(of_b.as_mut());
        assert!(got.is_ready() && futures::poll!(of_a.as_mut()).is_pending());
        drop(one);
        assert!(futures::poll!(of_a.as_mut()).is_ready());
    }
}
