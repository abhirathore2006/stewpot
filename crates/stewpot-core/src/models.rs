//! The models that can be chosen, as the providers list them (MDL-6).
//!
//! The lists come from other computers: they are limited, and a provider that does not answer keeps
//! nobody waiting for long and takes nothing away from the others.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use stewpot_protocol::{ModelInfo, ModelListResult, UnlistedProvider};

use crate::runtime::Runtime;
use crate::session::lock;

/// Models of one provider that are passed on.
const MAX_MODELS: usize = 2_000;
/// Characters of an ID, and of a name.
const MAX_ID: usize = 200;
/// Longest wait for a provider.
const WAIT: Duration = Duration::from_secs(10);
/// How long a list counts, and how long one that is not complete.
const FRESH: Duration = Duration::from_secs(600);
const FRESH_PART: Duration = Duration::from_secs(30);

/// The lists that were got last.
#[derive(Default)]
pub(crate) struct Listed(Mutex<Option<(Instant, ModelListResult)>>, OnceLock<tokio::sync::Mutex<()>>);

fn plain(s: &str) -> bool {
    !s.is_empty() && s.chars().count() <= MAX_ID && !s.chars().any(crate::questions::hidden)
}

pub(crate) async fn list(rt: &Arc<Runtime>) -> ModelListResult {
    // Those who ask at the same time get the same answer.
    let _one = rt.models.1.get_or_init(Default::default).lock().await;
    if let Some((at, l)) = &*lock(&rt.models.0) {
        if at.elapsed() < if l.unlisted.is_empty() { FRESH } else { FRESH_PART } {
            return with_plugins(rt, l.clone());
        }
    }
    let mut out = ModelListResult { default: rt.cfg.providers.default_model(), models: vec![], unlisted: vec![] };
    let asked = rt.cfg.providers.all().into_iter().map(|p| async move {
        let got = tokio::time::timeout(WAIT, p.models()).await;
        (p.id().to_string(), got.map_or_else(|_| Err("it did not answer in time".to_string()), |r| r.map_err(|e| e.message)))
    });
    for (id, got) in futures::future::join_all(asked).await {
        match got {
            Ok(all) => out.models.extend(all.into_iter().filter(|m| plain(&m.id)).take(MAX_MODELS).map(|m| ModelInfo {
                model: format!("{id}/{}", m.id),
                name: m.name.filter(|n| plain(n)),
                context: m.context,
            })),
            Err(why) => out.unlisted.push(UnlistedProvider { provider: id, why: why.chars().filter(|c| !crate::questions::hidden(*c)).take(MAX_ID).collect() }),
        }
    }
    *lock(&rt.models.0) = Some((Instant::now(), out.clone()));
    with_plugins(rt, out)
}

/// Those of plugins ask nobody, and can be on or off from one moment to the next.
fn with_plugins(rt: &Runtime, mut out: ModelListResult) -> ModelListResult {
    for (id, got) in rt.cfg.providers.of_plugins() {
        match got {
            Ok(all) => out.models.extend(all.into_iter().map(|m| ModelInfo { model: format!("{id}/{}", m.id), name: m.name, context: m.context })),
            Err(why) => out.unlisted.push(UnlistedProvider { provider: id, why }),
        }
    }
    out
}
