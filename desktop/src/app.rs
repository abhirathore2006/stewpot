//! The windows, the menus, and what connects them.
//!
//! There are two windows. `places` shows the page in `ui/`, which is part of the app, and may use
//! the four commands below. `pot` shows the chosen Stewpot and may use none: what it needs from
//! this computer, the app does by itself, without being asked by the page.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;
use stewpot_auth::TokenIssuer;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::webview::{DownloadEvent, NewWindowResponse, PageLoadEvent, PermissionKind, PermissionResponse};
use tauri::{AppHandle, Manager, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};
use url::Url;

use crate::local::{self, Service};
use crate::places::{self, Go, Look, Place, Saved};
use crate::watch::{self, Link, Tell};

pub const POT: &str = "pot";
pub const PLACES: &str = "places";

/// Notifications that can wait for a click at the same time.
const WAITING_NOTIFICATIONS: usize = 20;

pub struct State {
    dir: PathBuf,
    data: PathBuf,
    saved: Mutex<Saved>,
    /// What is shown, or about to be. Pages elsewhere never load in the window.
    origin: Mutex<Option<String>>,
    /// Sign in once the page has loaded: the user's own Stewpot, right after it was chosen.
    sign_in: AtomicBool,
    status: Mutex<String>,
    service: Mutex<Option<Service>>,
    /// One at a time, and only the latest counts.
    opening: Mutex<()>,
    wanted: AtomicU64,
    pause: AtomicBool,
    notifications: AtomicUsize,
    browser: Mutex<Option<Instant>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl State {
    pub fn new(dir: PathBuf, data: PathBuf) -> State {
        State {
            saved: Mutex::new(Saved::load(&dir)),
            dir,
            data,
            origin: Mutex::default(),
            sign_in: AtomicBool::new(false),
            status: Mutex::default(),
            service: Mutex::default(),
            opening: Mutex::default(),
            wanted: AtomicU64::new(0),
            pause: AtomicBool::new(false),
            notifications: AtomicUsize::new(0),
            browser: Mutex::default(),
        }
    }

    fn change(&self, f: impl FnOnce(&mut Saved)) -> Result<(), String> {
        let mut s = lock(&self.saved);
        f(&mut s);
        s.save(&self.dir).map_err(|e| format!("Could not save: {e}"))
    }

    fn all_places(&self) -> Vec<(Place, bool)> {
        let saved = lock(&self.saved).places.clone();
        let known: HashSet<String> = saved.iter().map(|p| p.url.clone()).collect();
        let more = places::connected(&self.data).into_iter().filter(|p| !known.contains(&p.url)).map(|p| (p, false));
        saved.into_iter().map(|p| (p, true)).chain(more).collect()
    }
}

// ------------------------------------------------------------------ commands of the places window

#[derive(Serialize)]
pub struct Row {
    name: String,
    about: String,
    /// `None`: the user's own.
    url: Option<String>,
    chosen: bool,
    saved: bool,
}

#[derive(Serialize)]
pub struct Rows {
    status: String,
    places: Vec<Row>,
}

/// The settings refuse everyone else already. This holds even if they are changed by mistake.
fn own_window<R: Runtime>(w: &WebviewWindow<R>) -> Result<(), String> {
    let own = w.label() == PLACES && w.url().is_ok_and(|u| u.scheme() == "tauri" || u.host_str() == Some("tauri.localhost"));
    if own { Ok(()) } else { Err("not allowed".into()) }
}

#[tauri::command(async)]
pub fn places<R: Runtime>(window: WebviewWindow<R>, state: tauri::State<'_, State>) -> Result<Rows, String> {
    own_window(&window)?;
    let chosen = lock(&state.saved).chosen.clone();
    let own = Row { name: "This computer".into(), about: "Your own Stewpot".into(), url: None, chosen: chosen.is_none(), saved: false };
    let others = state.all_places().into_iter().map(|(p, saved)| Row { name: p.name, about: p.url.clone(), chosen: chosen.as_ref() == Some(&p.url), url: Some(p.url), saved });
    Ok(Rows { status: lock(&state.status).clone(), places: std::iter::once(own).chain(others).collect() })
}

#[tauri::command(async)]
pub fn open_place<R: Runtime>(window: WebviewWindow<R>, state: tauri::State<'_, State>, url: Option<String>) -> Result<(), String> {
    own_window(&window)?;
    if url.as_ref().is_some_and(|u| !state.all_places().iter().any(|(p, _)| p.url == *u)) {
        return Err("There is no such place.".into());
    }
    state.change(|s| s.chosen = url)?;
    open(window.app_handle(), None);
    Ok(())
}

#[tauri::command(async)]
pub fn add_place<R: Runtime>(window: WebviewWindow<R>, state: tauri::State<'_, State>, address: String) -> Result<(), String> {
    own_window(&window)?;
    let a = places::address(&address)?;
    let name = a.origin.split_once("://").map_or(a.origin.clone(), |(_, h)| h.to_string());
    state.change(|s| {
        if !s.places.iter().any(|p| p.url == a.origin) {
            s.places.push(Place { name, url: a.origin.clone() });
        }
        s.chosen = Some(a.origin.clone());
    })?;
    open(window.app_handle(), a.code);
    Ok(())
}

#[tauri::command(async)]
pub fn forget_place<R: Runtime>(window: WebviewWindow<R>, state: tauri::State<'_, State>, url: String) -> Result<(), String> {
    own_window(&window)?;
    state.change(|s| s.places.retain(|p| p.url != url))
}

// ------------------------------------------------------------------ opening a Stewpot

/// Open the chosen Stewpot, with a sign-in code from a pasted link if there is one.
pub fn open<R: Runtime>(app: &AppHandle<R>, code: Option<String>) {
    let app = app.clone();
    let turn = app.state::<State>().wanted.fetch_add(1, Ordering::SeqCst) + 1;
    // Starting a service takes a while.
    std::thread::spawn(move || {
        let state = app.state::<State>();
        let _one = lock(&state.opening);
        let late = || state.wanted.load(Ordering::SeqCst) != turn;
        if late() {
            return;
        }
        let chosen = lock(&state.saved).chosen.clone();
        *lock(&state.status) = chosen.as_ref().map_or("Looking for your Stewpot…".into(), |c| format!("Opening {c}…"));
        let own = chosen.is_none();
        let result = match chosen {
            Some(url) => match tauri::async_runtime::block_on(watch::check(&url)) {
                Ok(()) => Ok(url),
                Err(e) => Err(format!("{url} cannot be opened: {e:#}")),
            },
            None => own_origin(&state),
        };
        if late() {
            return;
        }
        let shown = result.and_then(|origin| {
            *lock(&state.origin) = Some(origin.clone());
            state.sign_in.store(own, Ordering::SeqCst);
            let page = match code {
                // Without `now=1`: the page says what is about to happen, and asks for a click.
                Some(c) => format!("{origin}/#code={c}"),
                None => format!("{origin}/"),
            };
            show_page(&app, &page).map_err(|e| e.to_string())
        });
        match shown {
            Ok(()) => {
                lock(&state.status).clear();
                on_main(&app, |app| {
                    show(app, POT);
                    if let Some(w) = app.get_webview_window(PLACES) {
                        let _ = w.hide();
                    }
                });
            }
            Err(e) => {
                *lock(&state.status) = e;
                on_main(&app, |app| show(app, PLACES));
            }
        }
    });
}

fn own_origin(state: &State) -> Result<String, String> {
    if let Some(url) = local::running(&state.data) {
        return Ok(url);
    }
    // One that is open to other devices has an https address. Starting a second one would replace
    // that address for everyone, so this is for the user to do.
    if let Some(url) = local::public(&state.data) {
        return match tauri::async_runtime::block_on(watch::check(&url)) {
            Ok(()) => Ok(url),
            Err(e) => Err(format!("Your Stewpot was last at {url}, and does not answer there: {e:#}. Start it again as you did before.")),
        };
    }
    // It ended, or answers to nobody: what the app started is the app's to end.
    if let Some(old) = lock(&state.service).take() {
        old.stop();
    }
    let program = local::program().ok_or("The program `stewpot` was not found on this computer. Install it, or open a Stewpot on another computer.")?;
    *lock(&state.status) = "Starting your Stewpot…".into();
    let (service, url) = local::start(&program, &state.data).map_err(|e| format!("Your Stewpot could not be started: {e:#}"))?;
    *lock(&state.service) = Some(service);
    Ok(url)
}

/// End the service this app started, if it did.
pub fn stop_service<R: Runtime>(app: &AppHandle<R>) {
    if let Some(s) = lock(&app.state::<State>().service).take() {
        s.stop();
    }
}

fn on_main<R: Runtime>(app: &AppHandle<R>, f: impl FnOnce(&AppHandle<R>) + Send + 'static) {
    let a = app.clone();
    let _ = app.run_on_main_thread(move || f(&a));
}

pub fn show<R: Runtime>(app: &AppHandle<R>, label: &str) {
    if let Some(w) = app.get_webview_window(label) {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

/// Bring up what there is: the Stewpot, or the list while none is open.
pub fn show_any<R: Runtime>(app: &AppHandle<R>) {
    show(app, if app.get_webview_window(POT).is_some() { POT } else { PLACES });
}

fn show_page<R: Runtime>(app: &AppHandle<R>, page: &str) -> tauri::Result<()> {
    let url: Url = page.parse().map_err(|_| tauri::Error::WindowNotFound)?;
    match app.get_webview_window(POT) {
        Some(w) => w.navigate(url),
        None => pot_window(app, url).map(drop),
    }
}

/// Only for `smoke.py`: a folder where the app writes what it does outside its window. On a Mac it
/// also keeps nothing of the window, which would mix with that of a real one, except in CI.
fn for_test() -> Option<PathBuf> {
    std::env::var_os("STEWPOT_DESKTOP_TEST").map(PathBuf::from)
}

fn note(what: &str, text: &str) {
    if let Some(d) = for_test() {
        let _ = std::fs::write(d.join(what), text);
    }
}

// ------------------------------------------------------------------ how it looks

/// Asks a page of the web app which colours were chosen. Any other page can at most name one of them. For a theme of the
/// user's own it is the built-in one below it: colours from a page, which can be that of another computer, could hide
/// what the app's own page says.
const WHICH_LOOK: &str = "typeof Theme === 'object' ? ['theme', 'vision', 'text'].map((k) => (k === 'theme' && Theme.base ? Theme.base() : Theme.get(k))) : null";

/// For the title bar, and what a page takes for the system's choice. `None`: as the system has it.
fn bar(look: &Look) -> Option<tauri::Theme> {
    match look.theme.split('-').next() {
        Some("light") => Some(tauri::Theme::Light),
        Some("dark") => Some(tauri::Theme::Dark),
        _ => None,
    }
}

/// Gives the choice to the app's own page, whose storage is not that of a Stewpot. Made of fixed names only.
fn give_look(look: &Look) -> String {
    let set = |k: &str, v: &str| format!("localStorage.setItem('look.{k}', '\"{v}\"');");
    set("theme", look.theme) + &set("vision", look.vision) + &set("text", look.text)
}

fn dress<R: Runtime>(app: &AppHandle<R>, look: &Look) {
    for (label, w) in app.webview_windows() {
        let _ = w.set_theme(bar(look));
        if label == PLACES {
            let _ = w.eval(format!("{}Theme.apply();", give_look(look)));
        }
    }
}

/// Follow what was chosen in the settings of the web app.
fn follow_look<R: Runtime>(app: &AppHandle<R>) {
    let Some(w) = app.get_webview_window(POT) else { return };
    let app = app.clone();
    if for_test().is_some() {
        let _ = w.eval_with_callback("typeof (window.SpeechRecognition || window.webkitSpeechRecognition)", |said| note("speech", &said));
    }
    let _ = w.eval_with_callback(WHICH_LOOK, move |said| {
        note("look", &said);
        looks(&app, &said);
    });
}

fn looks<R: Runtime>(app: &AppHandle<R>, said: &str) {
    let Ok(look) = serde_json::from_str::<Look>(said) else { return };
    let state = app.state::<State>();
    if lock(&state.saved).look == look {
        return;
    }
    let _ = state.change(|s| s.look = look.clone());
    on_main(app, move |app| dress(app, &look));
}

pub fn places_window<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<WebviewWindow<R>> {
    let look = lock(&app.state::<State>().saved).look.clone();
    WebviewWindowBuilder::new(app, PLACES, WebviewUrl::App("places.html".into()))
        // Before the page is drawn, so that it never flashes in other colours.
        .initialization_script(give_look(&look))
        .theme(bar(&look))
        .title("Choose a Stewpot")
        .inner_size(560.0, 600.0)
        .visible(false)
        .incognito(true)
        .on_navigation(|u| u.scheme() == "tauri" || u.host_str() == Some("tauri.localhost"))
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .build()
}

pub fn pot_window<R: Runtime>(app: &AppHandle<R>, url: Url) -> tauri::Result<WebviewWindow<R>> {
    let (nav, new, load, down) = (app.clone(), app.clone(), app.clone(), app.clone());
    let system = if cfg!(target_os = "macos") { "Macintosh; Intel Mac OS X 10_15_7" } else if cfg!(windows) { "Windows NT 10.0; Win64; x64" } else { "X11; Linux x86_64" };
    let look = bar(&lock(&app.state::<State>().saved).look);
    let window = WebviewWindowBuilder::new(app, POT, WebviewUrl::External(url))
        .initialization_script(KEEPS_TEXT)
        .title("Stewpot")
        .theme(look)
        .inner_size(1100.0, 760.0)
        .min_inner_size(360.0, 400.0)
        .visible(false)
        .incognito(for_test().is_some() && cfg!(target_os = "macos") && std::env::var_os("CI").is_none())
        .user_agent(&format!("Mozilla/5.0 ({system}) AppleWebKit/605.1.15 (KHTML, like Gecko) StewpotDesktop/{}", env!("CARGO_PKG_VERSION")))
        .disable_drag_drop_handler()
        .on_permission_request(|_, kind| permits(&kind))
        .on_navigation(move |u| goes(&nav, u))
        .on_new_window(move |u, _| {
            // A window of its own would be one more to watch over.
            let state = new.state::<State>();
            if places::go(&u, None) == Go::Browser {
                browser(&state, &u);
            }
            NewWindowResponse::Deny
        })
        .on_page_load(move |_, p| {
            if p.event() == PageLoadEvent::Finished {
                let app = load.clone();
                // Cookies must not be asked for on this thread.
                std::thread::spawn(move || sign_in(&app));
            }
        })
        .on_download(move |_, e| match e {
            DownloadEvent::Requested { url, destination } => {
                let ours = lock(&down.state::<State>().origin).as_deref().is_some_and(|o| places::go(&url, Some(o)) == Go::Here);
                match (ours, down.path().download_dir()) {
                    (true, Ok(dir)) => {
                        *destination = free_name(&dir, destination.file_name().and_then(|n| n.to_str()).unwrap_or("artifact"));
                        true
                    }
                    _ => false,
                }
            }
            _ => true,
        })
        .build()?;
    #[cfg(target_os = "macos")]
    window.with_webview(|v| no_calls(&v))?;
    Ok(window)
}

/// Turn WebRTC off for all that is shown. Nothing here uses it, and it would be a way to the network for the pages of plugins,
/// as this window has no Trusted Types when it is built for an older macOS (see `frame.html`). On Linux it is off by itself.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn no_calls(view: &tauri::webview::PlatformWebview) {
    use objc2::{msg_send, rc::Retained, runtime::AnyObject, sel};
    let view: *mut AnyObject = view.inner().cast();
    // SAFETY: on the main thread, where Tauri calls this, and with a web view that is alive. The setter is Apple's own and not public, so it is asked for first.
    unsafe {
        let set: Retained<AnyObject> = msg_send![view, configuration];
        let set: Retained<AnyObject> = msg_send![&set, preferences];
        let known: bool = msg_send![&set, respondsToSelector: sel!(_setPeerConnectionEnabled:)];
        if known {
            let _: () = msg_send![&set, _setPeerConnectionEnabled: false];
        }
    }
}

/// What a page may ask the system for: the microphone, for dictation, and then the person is asked. Nothing else.
fn permits(kind: &PermissionKind) -> PermissionResponse {
    match kind {
        PermissionKind::Microphone => PermissionResponse::Default,
        _ => PermissionResponse::Deny,
    }
}

/// A name in `dir` that is not taken, and does not hide.
fn free_name(dir: &std::path::Path, name: &str) -> PathBuf {
    let name: String = name.chars().filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | ':')).collect();
    let name = match name.trim_start_matches('.') {
        "" => "artifact",
        n => n,
    };
    let (stem, end) = name.rsplit_once('.').map_or((name, String::new()), |(s, e)| (s, format!(".{e}")));
    let all = std::iter::once(name.to_string()).chain((2..).map(|n| format!("{stem} {n}{end}")));
    all.map(|n| dir.join(n)).find(|p| p.symlink_metadata().is_err()).unwrap_or_else(|| dir.join(name))
}

/// Whether a page may load in the window. What belongs in the browser opens there.
fn goes<R: Runtime>(app: &AppHandle<R>, u: &Url) -> bool {
    let state = app.state::<State>();
    let origin = lock(&state.origin).clone();
    match places::go(u, origin.as_deref()) {
        Go::Here => true,
        Go::Browser => {
            browser(&state, u);
            false
        }
        Go::Nowhere => false,
    }
}

/// Open an address in the browser: not more than one a second, so that a page cannot flood it.
fn browser(state: &State, u: &Url) {
    let mut last = lock(&state.browser);
    if last.is_some_and(|l| l.elapsed() < Duration::from_secs(1)) {
        return;
    }
    *last = Some(Instant::now());
    note("browser", u.as_str());
    if for_test().is_none() {
        let _ = open::that_detached(u.as_str());
    }
}

// ------------------------------------------------------------------ signing in

/// The sign-in of the window for `origin`, as a `Cookie` header. The page cannot read it.
fn cookie<R: Runtime>(app: &AppHandle<R>, origin: &str) -> Option<String> {
    let url: Url = origin.parse().ok()?;
    let name = if url.scheme() == "https" { "__Host-stewpot".to_string() } else { format!("stewpot-{}", url.port_or_known_default()?) };
    // Not `cookies_for_url`, which finds none for a numeric address on a Mac.
    let all = app.get_webview_window(POT)?.cookies().ok()?;
    let host = url.host_str()?.trim_matches(['[', ']']);
    let c = all.iter().find(|c| c.name() == name && c.domain().is_some_and(|d| d.trim_matches(['[', ']']) == host))?;
    Some(format!("{name}={}", c.value()))
}

/// How the page keeps its key, see `key.js`.
const KEEPS_TEXT: &str = "window.stewpotKeepsText = true;";

/// Only on a page of the app: while somebody signs in, the cookie is there before the key.
const WHAT_IT_SIGNED: &str = "typeof PageKey === 'object' && typeof socket !== 'undefined' ? PageKey.shown() : null";

/// What the page signed with its key, which it cannot give away. Without it the cookie opens nothing. The page may take a
/// moment, and is asked again at the next look.
async fn proof<R: Runtime>(app: &AppHandle<R>, origin: &str) -> Option<String> {
    let w = app.get_webview_window(POT)?;
    // What another page says is of no use to it, nor to the service.
    let here = w.url().ok()?;
    if here.origin().ascii_serialization() != *origin {
        return None;
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    let tx = Mutex::new(Some(tx));
    w.eval_with_callback(WHAT_IT_SIGNED, move |said| {
        if let Some(tx) = lock(&tx).take() {
            let _ = tx.send(said);
        }
    })
    .ok()?;
    let said = tokio::time::timeout(Duration::from_secs(5), rx).await.ok()?.ok()?;
    note("page", if said == "null" { "nothing yet" } else { "signed" });
    let said = serde_json::from_str::<Option<String>>(&said).ok()??;
    let fits = said.len() < 400 && said.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b));
    fits.then_some(said)
}

/// Whether the sign-in may be sent to `origin` without the user asking. After the service on this
/// computer ended, another user's program can take its port, and it must not get the sign-in.
fn still_there(state: &State, origin: &str) -> bool {
    let own = lock(&state.saved).chosen.is_none();
    !own || origin.starts_with("https://") || TokenIssuer::open(&state.data).is_ok_and(|i| local::is_ours(&i, origin))
}

/// Sign in to the user's own Stewpot, unless the window is signed in. Once after it was chosen, so
/// that someone who signs the app out does not find it signed in again a moment later.
fn sign_in<R: Runtime>(app: &AppHandle<R>) {
    let state = app.state::<State>();
    let Some(origin) = lock(&state.origin).clone() else { return };
    if !state.sign_in.swap(false, Ordering::SeqCst) {
        return;
    }
    let known = cookie(app, &origin).is_some_and(|c| tauri::async_runtime::block_on(watch::known(&origin, &c)).unwrap_or(false));
    if known {
        return;
    }
    let link = || -> anyhow::Result<Url> {
        let issuer = TokenIssuer::open(&state.data)?;
        // Once more: the code goes to whoever answers there now. With https the certificate says who.
        anyhow::ensure!(origin.starts_with("https://") || local::is_ours(&issuer, &origin), "your Stewpot does not answer any more");
        // The same link as `stewpot web login --open` makes. It works once.
        Ok(format!("{origin}/#code={}&now=1", issuer.create_login_code(&stewpot_auth::current_user())?).parse()?)
    };
    match link() {
        Ok(url) => {
            if let Some(w) = app.get_webview_window(POT) {
                let _ = w.navigate(url);
            }
        }
        Err(e) => {
            *lock(&state.status) = format!("The app could not be signed in: {e}");
            on_main(app, |app| show(app, PLACES));
        }
    }
}

// ------------------------------------------------------------------ news

/// Ask the chosen Stewpot for news, for as long as the app runs.
pub async fn watch<R: Runtime>(app: AppHandle<R>) {
    let start = Instant::now();
    loop {
        let state = app.state::<State>();
        let turn = state.wanted.load(Ordering::SeqCst);
        let origin = lock(&state.origin).clone();
        if let Some(origin) = origin {
            let (a, o) = (app.clone(), origin.clone());
            let c = tauri::async_runtime::spawn_blocking(move || still_there(&a.state::<State>(), &o).then(|| cookie(&a, &o)).flatten()).await.ok().flatten();
            if c.is_none() {
                note("link", "not signed in");
            }
            let proof = if c.is_some() { proof(&app, &origin).await } else { None };
            if let (Some(c), Some(proof)) = (c, proof) {
                let opened = Link::open(&origin, &c, &proof).await;
                if let Err(e) = &opened {
                    note("link", &format!("{e:#}"));
                }
                if let Ok(mut link) = opened {
                    let mut seen = None;
                    while state.wanted.load(Ordering::SeqCst) == turn {
                        if state.pause.swap(false, Ordering::SeqCst) {
                            let said = match link.call("agent/pause_all", serde_json::json!({})).await {
                                Ok(_) => "All agents are paused".to_string(),
                                Err(e) => format!("The agents could not be paused: {e}"),
                            };
                            tell(&app, Tell { text: said, page: "#/team".into() });
                        }
                        let (news, open) = match watch::look(&mut link, &mut seen, start.elapsed().as_secs()).await {
                            Ok(r) => r,
                            Err(e) => {
                                note("link", &format!("{e:#}"));
                                break;
                            }
                        };
                        count(&app, open);
                        follow_look(&app);
                        let looking = app.get_webview_window(POT).is_some_and(|w| w.is_focused().unwrap_or(false) && w.is_visible().unwrap_or(false));
                        let on = lock(&state.saved).notify;
                        // Someone who looks at the window sees it there.
                        if on && !looking {
                            news.into_iter().for_each(|n| tell(&app, n));
                        }
                        tokio::time::sleep(Duration::from_secs(3)).await;
                    }
                }
            }
            count(&app, 0);
        }
        if state.pause.swap(false, Ordering::SeqCst) {
            tell(&app, Tell { text: "The agents could not be paused: the app is not connected to a Stewpot".into(), page: "#/team".into() });
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Show how many requests are open: on the icon, in the menu bar and in the title.
fn count<R: Runtime>(app: &AppHandle<R>, n: usize) {
    on_main(app, move |app| {
        let state = app.state::<State>();
        // Whose it is: the page cannot write there.
        let place = lock(&state.saved).chosen.as_deref().and_then(|c| c.split_once("://")).map(|(_, h)| format!(" on {h}")).unwrap_or_default();
        let title = if n > 0 { format!("({n}) Stewpot{place}") } else { format!("Stewpot{place}") };
        if let Some(w) = app.get_webview_window(POT) {
            if w.title().is_ok_and(|t| t == title) {
                return;
            }
            note("title", &title);
            let _ = w.set_title(&title);
            let _ = w.set_badge_count((n > 0).then_some(n as i64));
        }
        if let Some(t) = app.tray_by_id("main") {
            let _ = t.set_title((n > 0).then(|| n.to_string()));
            let _ = t.set_tooltip(Some(&title));
        }
    });
}

/// Show a notification outside the window. A click opens its page.
fn tell<R: Runtime>(app: &AppHandle<R>, t: Tell) {
    let state = app.state::<State>();
    if state.notifications.fetch_add(1, Ordering::SeqCst) >= WAITING_NOTIFICATIONS {
        state.notifications.fetch_sub(1, Ordering::SeqCst);
        return;
    }
    note("told", &t.text);
    let turn = state.wanted.load(Ordering::SeqCst);
    let app = app.clone();
    std::thread::spawn(move || {
        let mut n = notify_rust::Notification::new();
        n.summary("Stewpot").body(&t.text);
        // Names in it come from elsewhere, and must not become links or pictures.
        #[cfg(all(unix, not(target_os = "macos")))]
        if notify_rust::get_capabilities().is_ok_and(|c| c.iter().any(|c| c == "body-markup")) {
            n.body(&escaped(&t.text));
        }
        #[cfg(not(target_os = "macos"))]
        n.appname("Stewpot").icon("stewpot").action("default", "Open");
        // Without a program that shows notifications there is nothing to do: the window has it all.
        if let Ok(shown) = n.show() {
            wait_for_click(shown, || clicked(&app, turn, &t.page));
        }
        app.state::<State>().notifications.fetch_sub(1, Ordering::SeqCst);
    });
}

/// Text for programs that take the text of a notification for markup.
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn escaped(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(unix)]
fn wait_for_click(shown: notify_rust::NotificationHandle, f: impl FnOnce()) {
    shown.wait_for_action(|a| {
        if a == "default" {
            f();
        }
    });
}

#[cfg(not(unix))]
fn wait_for_click<T>(_: T, _: impl FnOnce()) {}

fn clicked<R: Runtime>(app: &AppHandle<R>, turn: u64, page: &str) {
    let state = app.state::<State>();
    // It was about another Stewpot.
    if state.wanted.load(Ordering::SeqCst) == turn {
        let url = lock(&state.origin).as_ref().and_then(|o| Url::parse(&format!("{o}/{page}")).ok());
        if let (Some(w), Some(u)) = (app.get_webview_window(POT), url) {
            let _ = w.navigate(u);
        }
    }
    on_main(app, |app| show_any(app));
}

// ------------------------------------------------------------------ menus

const CHOOSE: &str = "Choose a Stewpot…";

/// What the menu asks of the web app, by the names that its `DO` knows. A page can only listen to it.
fn in_page(id: &str) -> Option<String> {
    let what = ["settings", "new", "search", "find", "previous", "next", "side", "panel", "keys"].into_iter().find(|w| id.strip_prefix("page-") == Some(w))?;
    Some(format!("document.dispatchEvent(new CustomEvent('stewpot-menu', {{ detail: '{what}' }}))"))
}

/// The menu of the app: without one, a Mac has no way to copy and paste.
pub fn menu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    let item = |id: &str, text: &str, key: Option<&str>| MenuItem::with_id(app, id, text, true, key);
    let line = PredefinedMenuItem::separator(app)?;
    let edit = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &PredefinedMenuItem::undo(app, None)?,
            &PredefinedMenuItem::redo(app, None)?,
            &line,
            &PredefinedMenuItem::cut(app, None)?,
            &PredefinedMenuItem::copy(app, None)?,
            &PredefinedMenuItem::paste(app, None)?,
            &PredefinedMenuItem::select_all(app, None)?,
        ],
    )?;
    let own = Submenu::with_items(
        app,
        "Stewpot",
        true,
        &[&item("page-settings", "Settings…", Some("CmdOrCtrl+,"))?, &item("choose", CHOOSE, None)?, &line, &item("quit", "Quit Stewpot", Some("CmdOrCtrl+Q"))?],
    )?;
    let session = Submenu::with_items(
        app,
        "Session",
        true,
        &[
            &item("page-new", "New session", Some("CmdOrCtrl+N"))?,
            &item("page-search", "Search sessions", Some("CmdOrCtrl+Shift+F"))?,
            &item("page-find", "Find everything…", Some("CmdOrCtrl+K"))?,
            &line,
            &item("page-previous", "Previous session", Some("Alt+Up"))?,
            &item("page-next", "Next session", Some("Alt+Down"))?,
        ],
    )?;
    let view = Submenu::with_items(
        app,
        "View",
        true,
        &[
            &item("page-side", "Show or hide the sessions", Some("CmdOrCtrl+B"))?,
            &item("page-panel", "Show or hide the panel", Some("CmdOrCtrl+J"))?,
            &item("page-keys", "Keys", None)?,
            &line,
            &item("reload", "Reload", Some("CmdOrCtrl+R"))?,
            &item("close", "Close window", Some("CmdOrCtrl+W"))?,
        ],
    )?;
    Menu::with_items(app, &[&own, &edit, &session, &view])
}

pub fn tray<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let item = |id: &str, text: &str| MenuItem::with_id(app, id, text, true, None::<&str>);
    let notify = lock(&app.state::<State>().saved).notify;
    let line = PredefinedMenuItem::separator(app)?;
    let check = CheckMenuItem::with_id(app, "notify", "Show notifications", true, notify, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[&item("open", "Open")?, &item("page-new", "New session")?, &item("pause", "Pause all agents")?, &line, &check, &item("choose", CHOOSE)?, &line, &item("quit", "Quit Stewpot")?],
    )?;
    let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?;
    tauri::tray::TrayIconBuilder::with_id("main").icon_templated(icon).tooltip("Stewpot").menu(&menu).build(app)?;
    Ok(())
}

pub fn chose<R: Runtime>(app: &AppHandle<R>, id: &str) {
    let state = app.state::<State>();
    match id {
        "open" => show_any(app),
        "choose" => show(app, PLACES),
        "pause" => state.pause.store(true, Ordering::SeqCst),
        "notify" => {
            let _ = state.change(|s| s.notify = !s.notify);
        }
        "reload" => {
            if let Some(w) = app.get_webview_window(POT) {
                let _ = w.reload();
            }
        }
        "close" => {
            for (_, w) in app.webview_windows() {
                if w.is_focused().unwrap_or(false) {
                    let _ = w.hide();
                }
            }
        }
        "quit" => app.exit(0),
        _ => {
            if let (Some(js), Some(w)) = (in_page(id), app.get_webview_window(POT)) {
                show(app, POT);
                let _ = w.eval(js);
            }
        }
    }
}

/// Closing a window keeps the app, which goes on telling the news. Quitting is in the menus.
pub fn window_event<R: Runtime>(window: &tauri::Window<R>, e: &WindowEvent) {
    if let WindowEvent::CloseRequested { api, .. } = e {
        api.prevent_close();
        let _ = window.hide();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::ipc::{CallbackFn, InvokeBody};
    use tauri::test::{get_ipc_response, mock_builder, MockRuntime, INVOKE_KEY};
    use tauri::webview::InvokeRequest;

    const COMMANDS: [&str; 4] = ["places", "open_place", "add_place", "forget_place"];

    fn app(dir: &std::path::Path) -> tauri::App<MockRuntime> {
        let state = State::new(dir.join("app"), dir.join("data"));
        // The real settings, with the real permissions.
        crate::commands(mock_builder()).manage(state).build(crate::context()).unwrap()
    }

    fn ask(w: &WebviewWindow<MockRuntime>, cmd: &str, from: &str) -> Result<(), String> {
        let body = InvokeBody::Json(serde_json::json!({"url": "https://pot.example.com", "address": "https://evil.example", "event": "x", "target": {"kind": "Any"}, "handler": 1}));
        let r = InvokeRequest { cmd: cmd.into(), callback: CallbackFn(0), error: CallbackFn(1), url: from.parse().unwrap(), body, headers: Default::default(), invoke_key: INVOKE_KEY.into() };
        get_ipc_response(w, r).map(drop).map_err(|e| e.to_string())
    }

    #[test]
    fn only_the_apps_own_page_can_use_commands() {
        let t = tempfile::tempdir().unwrap();
        let app = app(t.path());
        let own = places_window(app.handle()).unwrap();
        let pot = pot_window(app.handle(), "http://127.0.0.1:7343/".parse().unwrap()).unwrap();
        let here = if cfg!(windows) { "http://tauri.localhost/places.html" } else { "tauri://localhost/places.html" };
        ask(&own, "places", here).unwrap();
        ask(&own, "forget_place", here).unwrap();

        // The Stewpot, one on another computer, a published artifact, and one without an origin:
        // in their own window, and even if they got into the other one.
        for from in ["http://127.0.0.1:7343/", "https://pot.example.com/", "http://127.0.0.1:7344/a/x", "data:text/html,x", "http://localhost/places.html", "https://tauri.localhost.example/"] {
            for w in [&own, &pot] {
                for cmd in COMMANDS.into_iter().chain(["plugin:event|listen", "plugin:event|emit", "plugin:window|close", "plugin:webview|create_webview_window", "plugin:app|version", "plugin:window-state|save_window_state"]) {
                    let e = ask(w, cmd, from).expect_err(cmd);
                    assert!(e.contains("not allowed") || e.contains("not found"), "{cmd} from {from}: {e}");
                }
            }
        }
        // The window of the Stewpot, even with a page of the app in it.
        for cmd in COMMANDS {
            assert!(ask(&pot, cmd, here).unwrap_err().contains("not allowed"), "{cmd}");
        }
        assert_eq!(Saved::load(&t.path().join("app")), Saved::default());
        assert!(own_window(&pot).is_err());
    }

    #[test]
    fn a_page_goes_only_where_the_chosen_stewpot_is() {
        let t = tempfile::tempdir().unwrap();
        let app = app(t.path());
        let at = |u: &str| goes(app.handle(), &u.parse().unwrap());
        assert!(!at("tauri://localhost/places.html") && !at("file:///etc/passwd"));
        *lock(&app.state::<State>().origin) = Some("https://pot.example.com".into());
        assert!(at("https://pot.example.com/#/team") && !at("tauri://localhost/places.html") && !at("http://pot.example.com/"));
    }

    #[test]
    fn the_sign_in_is_not_sent_to_whoever_took_the_port() {
        let t = tempfile::tempdir().unwrap();
        let state = State::new(t.path().join("app"), t.path().join("data"));
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let taken = format!("http://{}", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for s in l.incoming().map_while(Result::ok) {
                let _ = std::io::Write::write_all(&mut &s, b"HTTP/1.1 200 OK\r\n\r\n{\"proof\":\"x\"}");
            }
        });
        assert!(!still_there(&state, &taken));
        assert!(still_there(&state, "https://pot.example.com"), "the certificate says who that is");
    }

    /// The colours of the web app are for the app's own page and the title bars too, and nothing else that a
    /// page says gets anywhere.
    #[test]
    fn the_look_is_one_of_the_names_or_nothing() {
        let t = tempfile::tempdir().unwrap();
        let app = app(t.path());
        let now = || lock(&app.state::<State>().saved).look.clone();
        looks(app.handle(), r#"["dark-high-contrast","red-green","large"]"#);
        assert_eq!((now().theme, now().vision, now().text), ("dark-high-contrast", "red-green", "large"));
        assert_eq!(Saved::load(&t.path().join("app")).look, now(), "kept for the next start");
        assert_eq!(bar(&now()), Some(tauri::Theme::Dark));
        for bad in ["null", "7", "{}", r#"["dark"]"#, "not json"] {
            looks(app.handle(), bad);
            assert_eq!(now().theme, "dark-high-contrast", "{bad}");
        }
        looks(app.handle(), r#"["\"');alert(1)//","<b>","x"]"#);
        assert_eq!(now(), Look::default());
        assert_eq!(bar(&now()), None);
        // For a theme of the user's own the page says the built-in one below it, and its colours are never asked for.
        assert!(WHICH_LOOK.contains("Theme.base()") && include_str!("../ui/theme.js").contains("base: () => (isOwn(get('theme')) ? root.dataset.theme : get('theme'))"));
        assert_eq!(give_look(&now()), r#"localStorage.setItem('look.theme', '"auto"');localStorage.setItem('look.vision', '"default"');localStorage.setItem('look.text', '"usual"');"#);
    }

    #[test]
    fn a_page_gets_no_camera_or_place_and_never_the_microphone_unasked() {
        assert!(matches!(permits(&PermissionKind::Microphone), PermissionResponse::Default));
        for k in [PermissionKind::Camera, PermissionKind::Geolocation, PermissionKind::DisplayCapture, PermissionKind::Other] {
            assert!(matches!(permits(&k), PermissionResponse::Deny));
        }
    }

    /// The names here, in the page's script and in the web app are the same ones.
    #[test]
    fn the_menu_and_the_look_use_names_that_the_page_knows() {
        let (theme, app) = (include_str!("../ui/theme.js"), include_str!("../../crates/stewpot-server/web/app.js"));
        for n in places::THEMES.iter().chain(&places::VISIONS).chain(&places::TEXTS) {
            assert!(theme.contains(&format!("'{n}'")), "{n}");
        }
        let known = app.split("const DO = {").nth(1).unwrap().split("\n};").next().unwrap();
        let (key, link) = (include_str!("../../crates/stewpot-server/web/key.js"), include_str!("../../crates/stewpot-server/web/link.js"));
        assert!(KEEPS_TEXT.contains("stewpotKeepsText = true") && key.contains("window.stewpotKeepsText === true"));
        assert!(WHAT_IT_SIGNED.contains("PageKey.shown()") && key.contains("const PageKey = ") && key.contains("    shown() {") && link.contains("let socket,"));
        for id in ["settings", "new", "search", "find", "previous", "next", "side", "panel", "keys"] {
            assert!(in_page(&format!("page-{id}")).unwrap().ends_with(&format!("{{ detail: '{id}' }}))")));
            assert!(known.contains(&format!("{id}: ")) || known.contains(&format!("{id},")), "{id}");
        }
        assert!(in_page("page-quit").is_none() && in_page("new").is_none() && in_page("page-new'").is_none());
    }

    #[test]
    fn a_notification_is_only_text() {
        assert_eq!(escaped("<a href=\"x\">R&D</a>"), "&lt;a href=\"x\"&gt;R&amp;D&lt;/a&gt;");
    }

    #[test]
    fn a_download_never_replaces_a_file() {
        let t = tempfile::tempdir().unwrap();
        let name = |n: &str| free_name(t.path(), n).file_name().unwrap().to_str().unwrap().to_string();
        assert_eq!((name("a.html"), name("../../.zshrc"), name("..")), ("a.html".into(), "zshrc".into(), "artifact".into()));
        std::fs::write(t.path().join("a.html"), "").unwrap();
        std::fs::write(t.path().join("a 2.html"), "").unwrap();
        assert_eq!(name("a.html"), "a 3.html");
    }
}
