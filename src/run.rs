//! Runs a job: opens the page in a fresh Chrome, lets the script run there, and gathers what it gives.

use crate::{
    VERSION,
    chrome::{Chrome, Line, exception},
    files, log, machine, tunnel,
    wire::{Answer, Job, Report, Run},
};
use anyhow::{Context, Result, bail};
use quinn::Connection;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, watch},
    time::{sleep, timeout},
};

const HELPER: &str = include_str!("page.js");
const BINDING: &str = "__winbench";

/// What the script asked for.
#[derive(Deserialize)]
struct Request {
    id: u64,
    verb: Verb,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Verb {
    KeyDown(String),
    KeyUp(String),
    MouseMove { x: f64, y: f64 },
    MouseDown { x: f64, y: f64, button: Button },
    MouseUp { x: f64, y: f64, button: Button },
    Wheel { x: f64, y: f64, dx: f64, dy: f64 },
    Picture(String),
    Log(String),
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Button {
    Left,
    Right,
    Middle,
}
impl Button {
    fn name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Middle => "middle",
        }
    }
}

/// A key: its `key`, its `code`, its number in Windows and the bit it has among the modifiers.
#[derive(Debug, PartialEq)]
struct Key {
    key: String,
    code: String,
    number: u32,
    modifier: u32,
}

fn key(name: &str) -> Result<Key> {
    let named = |key: &str, code: &str, number, modifier| Key { key: key.into(), code: code.into(), number, modifier };
    let mut letters = name.chars();
    if let (Some(c), None) = (letters.next(), letters.next()) {
        let upper = c.to_ascii_uppercase();
        if c.is_ascii_alphabetic() {
            return Ok(named(name, &format!("Key{upper}"), u32::from(upper), 0));
        }
        if c.is_ascii_digit() {
            return Ok(named(name, &format!("Digit{c}"), u32::from(c), 0));
        }
    }
    if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<u32>().ok())
        && (1..=12).contains(&n)
    {
        return Ok(named(name, name, 111 + n, 0));
    }
    Ok(match name {
        " " | "Space" => named(" ", "Space", 32, 0),
        "Enter" => named("Enter", "Enter", 13, 0),
        "Escape" => named("Escape", "Escape", 27, 0),
        "Tab" => named("Tab", "Tab", 9, 0),
        "Backspace" => named("Backspace", "Backspace", 8, 0),
        "ArrowLeft" => named(name, name, 37, 0),
        "ArrowUp" => named(name, name, 38, 0),
        "ArrowRight" => named(name, name, 39, 0),
        "ArrowDown" => named(name, name, 40, 0),
        "Alt" => named("Alt", "AltLeft", 18, 1),
        "Control" => named("Control", "ControlLeft", 17, 2),
        "Shift" => named("Shift", "ShiftLeft", 16, 8),
        _ => bail!("no such key: {name}"),
    })
}

/// The hands on the keyboard and mouse.
struct Hands {
    page: Line,
    modifiers: u32,
}

impl Hands {
    async fn key(&mut self, name: &str, down: bool) -> Result<()> {
        let Key { key, code, number, modifier } = key(name)?;
        if down {
            self.modifiers |= modifier;
        } else {
            self.modifiers &= !modifier;
        }
        let mut params = json!({
            "type": if down { "rawKeyDown" } else { "keyUp" },
            "key": key, "code": code, "windowsVirtualKeyCode": number, "modifiers": self.modifiers,
        });
        // A key that writes something also needs what it writes.
        if down
            && key.chars().count() == 1
            && self.modifiers & 3 == 0
            && let Some(params) = params.as_object_mut()
        {
            params.insert("type".into(), json!("keyDown"));
            params.insert("text".into(), json!(key));
        }
        self.page.ask("Input.dispatchKeyEvent", params).await?;
        Ok(())
    }

    async fn mouse(&self, kind: &str, x: f64, y: f64, more: Value) -> Result<()> {
        let mut params = json!({ "type": kind, "x": x, "y": y, "modifiers": self.modifiers });
        if let (Some(params), Value::Object(more)) = (params.as_object_mut(), more) {
            params.extend(more);
        }
        self.page.ask("Input.dispatchMouseEvent", params).await?;
        Ok(())
    }

    async fn act(&mut self, verb: Verb, out: &mpsc::Sender<Answer>) -> Result<()> {
        match verb {
            Verb::KeyDown(name) => self.key(&name, true).await,
            Verb::KeyUp(name) => self.key(&name, false).await,
            Verb::MouseMove { x, y } => self.mouse("mouseMoved", x, y, json!({})).await,
            Verb::MouseDown { x, y, button } => {
                self.mouse("mousePressed", x, y, json!({ "button": button.name(), "clickCount": 1 })).await
            }
            Verb::MouseUp { x, y, button } => {
                self.mouse("mouseReleased", x, y, json!({ "button": button.name(), "clickCount": 1 })).await
            }
            Verb::Wheel { x, y, dx, dy } => {
                self.mouse("mouseWheel", x, y, json!({ "deltaX": dx, "deltaY": dy })).await
            }
            Verb::Picture(name) => {
                let picture = self.page.ask("Page.captureScreenshot", json!({ "format": "png" })).await?;
                let png = picture.get("data").and_then(Value::as_str).context("no picture")?.to_owned();
                out.send(Answer::Picture { name, png }).await.ok().context("the controller has gone")
            }
            Verb::Log(text) => out.send(Answer::Log(text)).await.ok().context("the controller has gone"),
        }
    }
}

/// A folder that is deleted when it is no longer needed, unless it is one to keep.
struct Profile {
    path: PathBuf,
    keep: bool,
    /// Nothing has used it yet.
    new: bool,
}

impl Profile {
    fn new(folder: &Path) -> Result<Self> {
        let mut name = [0; 8];
        getrandom::fill(&mut name).map_err(|e| anyhow::anyhow!("no random numbers: {e}"))?;
        let path = folder.join(crate::identity::hex(&name));
        std::fs::create_dir_all(&path)?;
        Ok(Self { path, keep: false, new: true })
    }

    /// The one that has this name, which `Job::check` has looked at.
    fn kept(folder: &Path, name: &str) -> Result<Self> {
        let path = folder.join(name);
        let new = !path.exists();
        std::fs::create_dir_all(&path)?;
        // Chrome leaves some of these each time, and needs none of them again.
        for passing in ["Temp", "BrowserMetrics"] {
            tidy(&path.join(passing));
        }
        Ok(Self { path, keep: true, new })
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        // Windows may hold a file for a moment after Chrome has closed. Whatever is left goes before the next job.
        for _ in 0..25 {
            if std::fs::remove_dir_all(&self.path).is_ok() || !self.path.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

/// Run all of a job. `folder` is where the agent keeps everything. Work ends early when `stop` turns true.
pub async fn run(
    job: Job,
    connection: Connection,
    folder: PathBuf,
    out: mpsc::Sender<Answer>,
    mut stop: watch::Receiver<bool>,
) -> Result<Report> {
    job.check()?;
    if machine::locked() {
        bail!("the PC is locked, so Chrome could not draw. Unlock it and try again");
    }
    let profiles = folder.join("profiles");
    tidy(&profiles);
    let _awake = machine::awake();
    let mut report = Report { winbench: VERSION.to_owned(), machine: machine::machine(), job: job.clone(), runs: Vec::new() };
    // One address for all runs, because Chrome keeps what it caches by the address of the page.
    let (address, listener) = tunnel::listen(job.keep.is_some()).await?;
    let url = format!("http://{address}{}", job.path);
    let way_back = tunnel::carry(listener, connection.clone());
    tokio::pin!(way_back);
    let of = job.cold + job.warm;
    let mut profile = match &job.keep {
        Some(name) => Profile::kept(&folder.join("kept"), name)?,
        None => Profile::new(&profiles)?,
    };
    for run in 1..=of {
        if run > 1 && run <= job.cold {
            profile = Profile::new(&profiles)?;
        }
        let cold = std::mem::take(&mut profile.new);
        out.send(Answer::Began { run, of, cold }).await.ok().context("the controller has gone")?;
        let mut one = Run { cold, busy_before: machine::busy().await, ..Run::default() };
        let mut problems = Vec::new();
        let work = once(&job, &url, &profile.path, &out, &mut one, &mut problems);
        let ended = tokio::select! {
            done = async {
                if job.until_closed {
                    return work.await;
                }
                timeout(Duration::from_secs(job.timeout), work)
                    .await
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("the run took longer than {} s", job.timeout)))
            } => done,
            _ = stop.wait_for(|stop| *stop) => Err(anyhow::anyhow!("stopped on the PC")),
            broken = &mut way_back => return broken.context("the way back to the controller broke").map(|()| report),
            reason = connection.closed() => return Err(reason).context("the controller has gone"),
        };
        one.problems = problems;
        one.profile_parts = files::kept(&profile.path);
        one.profile_bytes = one.profile_parts.iter().map(|k| k.bytes).sum();
        one.profile_parts.truncate(6);
        one.error = ended.err().map(|e| format!("{e:#}"));
        let failed = one.error.is_some();
        report.runs.push(one);
        if failed {
            break;
        }
    }
    Ok(report)
}

async fn once(
    job: &Job,
    url: &str,
    profile: &Path,
    out: &mpsc::Sender<Answer>,
    run: &mut Run,
    problems: &mut Vec<String>,
) -> Result<()> {
    let mut chrome = Chrome::start(job, profile).await?;
    let ended = if job.until_closed {
        match stay(job, url, &mut chrome, out, run, problems).await {
            // Whoever closes the window may do so at any moment, even while the page still loads.
            Err(_) if !chrome.is_open().await => Ok(()),
            ended => ended,
        }
    } else {
        visit(job, url, &mut chrome, out, run, problems).await
    };
    chrome.close().await;
    ended
}

/// Open the page for a person, and wait until they close its window. The page gets none of the helpers of a script.
async fn stay(
    job: &Job,
    url: &str,
    chrome: &mut Chrome,
    out: &mpsc::Sender<Answer>,
    run: &mut Run,
    problems: &mut Vec<String>,
) -> Result<()> {
    let (browser, page) = (chrome.browser.clone(), chrome.page.clone());
    about_browser(&browser, run).await?;
    for domain in ["Runtime.enable", "Log.enable", "Inspector.enable"] {
        page.ask(domain, json!({})).await?;
    }
    // On a Mac, Chrome goes on without a window, so its end alone does not say that the window was closed.
    browser.ask("Target.setDiscoverTargets", json!({ "discover": true })).await?;
    let window = browser.ask("Browser.getWindowForTarget", json!({ "targetId": chrome.target })).await?;
    let state = if job.fullscreen { "fullscreen" } else { "maximized" };
    let bounds = json!({ "windowId": window.get("windowId"), "bounds": { "windowState": state } });
    browser.ask("Browser.setWindowBounds", bounds).await?;
    page.ask("Page.bringToFront", json!({})).await?;
    go(&page, url).await?;
    out.send(Answer::Log("The page is open, until somebody closes its window.".to_owned()))
        .await
        .ok()
        .context("the controller has gone")?;
    while let Some(event) = chrome.events.recv().await {
        match event.method.as_str() {
            "Target.targetDestroyed" if event.params.get("targetId").and_then(Value::as_str) == Some(&chrome.target) => {
                break;
            }
            "Inspector.targetCrashed" => bail!("the page crashed"),
            method => problems.extend(problem(method, &event.params).filter(|_| problems.len() < 200)),
        }
    }
    Ok(())
}

async fn go(page: &Line, url: &str) -> Result<()> {
    let gone = page.ask("Page.navigate", json!({ "url": url })).await?;
    if let Some(error) = gone.get("errorText").and_then(Value::as_str) {
        bail!("the page did not load ({error}). Is the server on the controller running?");
    }
    Ok(())
}

async fn about_browser(browser: &Line, run: &mut Run) -> Result<()> {
    let version = browser.ask("Browser.getVersion", json!({})).await?;
    run.browser = version.get("product").and_then(Value::as_str).unwrap_or_default().to_owned();
    let system = browser.ask("SystemInfo.getInfo", json!({})).await?;
    run.gpu = json!({
        "devices": system.pointer("/gpu/devices"),
        "renderer": system.pointer("/gpu/auxAttributes/glRenderer"),
        "webgpu": system.pointer("/gpu/featureStatus/webgpu"),
    });
    Ok(())
}

async fn visit(
    job: &Job,
    url: &str,
    chrome: &mut Chrome,
    out: &mpsc::Sender<Answer>,
    run: &mut Run,
    problems: &mut Vec<String>,
) -> Result<()> {
    let (browser, page) = (chrome.browser.clone(), chrome.page.clone());
    for domain in ["Runtime.enable", "Page.enable", "Log.enable", "Inspector.enable"] {
        page.ask(domain, json!({})).await?;
    }
    page.ask("Runtime.addBinding", json!({ "name": BINDING })).await?;
    page.ask("Page.addScriptToEvaluateOnNewDocument", json!({ "source": HELPER })).await?;
    fit(job, &browser, &page, &chrome.target).await?;
    page.ask("Page.bringToFront", json!({})).await?;

    let mut hands = Hands { page: page.clone(), modifiers: 0 };
    let began = Instant::now();
    go(&page, url).await?;
    let script = async {
        // The navigation has begun, so this is the new page, and it waits until all of it has loaded.
        page.evaluate(LOADED).await?;
        let loaded = began.elapsed();
        page.evaluate(PAINTED).await?;
        let result = page.evaluate(&format!("(async () => {{\n{}\n}})()", job.script)).await?;
        anyhow::Ok((loaded, result))
    };
    tokio::pin!(script);
    let (loaded, result) = loop {
        tokio::select! {
            ended = &mut script => break ended.context("the script failed")?,
            event = chrome.events.recv() => {
                let event = event.context("Chrome closed during the run")?;
                match event.method.as_str() {
                    "Runtime.bindingCalled" => {
                        let payload = event.params.get("payload").and_then(Value::as_str).unwrap_or_default();
                        let Ok(Request { id, verb }) = serde_json::from_str(payload) else {
                            bail!("the script asked for something unknown: {payload}");
                        };
                        let error = hands.act(verb, out).await.err().map(|e| format!("{e:#}"));
                        page.evaluate(&format!("winbench.settle({id}, {})", json!(error))).await?;
                    }
                    "Inspector.targetCrashed" => bail!("the page crashed"),
                    method => problems.extend(problem(method, &event.params).filter(|_| problems.len() < 200)),
                }
            }
        }
    };
    run.load_ms = loaded.as_secs_f64() * 1000.0;
    run.result = result;
    run.page = page.evaluate(ABOUT_PAGE).await?;
    about_browser(&browser, run).await
}

const LOADED: &str =
    "new Promise((done) => document.readyState === 'complete' ? done() : addEventListener('load', () => done()))";

/// Chrome drops keys and clicks that come before a page is first painted.
const PAINTED: &str = "new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(done, 100))))";

const ABOUT_PAGE: &str = "(async () => {
  const info = (await navigator.gpu?.requestAdapter({ powerPreference: 'high-performance' }))?.info
  return {
    width: innerWidth, height: innerHeight, scale: devicePixelRatio,
    visible: document.visibilityState === 'visible', focused: document.hasFocus(),
    adapter: info ? { vendor: info.vendor, architecture: info.architecture, device: info.device, description: info.description } : null,
  }
})()";

/// Give the page itself the size that was asked for, whatever frame Windows puts round it.
async fn fit(job: &Job, browser: &Line, page: &Line, target: &str) -> Result<()> {
    let window = browser.ask("Browser.getWindowForTarget", json!({ "targetId": target })).await?;
    let id = window.get("windowId").cloned().context("the page has no window")?;
    let set = |bounds: Value| browser.ask("Browser.setWindowBounds", json!({ "windowId": id, "bounds": bounds }));
    if job.fullscreen {
        set(json!({ "windowState": "fullscreen" })).await?;
        sleep(Duration::from_millis(1500)).await;
        return Ok(());
    }
    for _ in 0..3 {
        let inner = page.evaluate("[innerWidth, innerHeight]").await?;
        let bounds = browser.ask("Browser.getWindowBounds", json!({ "windowId": id })).await?;
        let read = |from: &Value, path: &str| from.pointer(path).and_then(Value::as_i64).context("the window has no size");
        let (short, low) =
            (i64::from(job.width) - read(&inner, "/0")?, i64::from(job.height) - read(&inner, "/1")?);
        if (short, low) == (0, 0) {
            break;
        }
        set(json!({
            "left": 0, "top": 0,
            "width": read(&bounds, "/bounds/width")? + short,
            "height": read(&bounds, "/bounds/height")? + low,
        }))
        .await?;
        sleep(Duration::from_millis(300)).await;
    }
    Ok(())
}

/// What went wrong in the page, if this event says so.
fn problem(method: &str, params: &Value) -> Option<String> {
    let text = match method {
        "Runtime.exceptionThrown" => exception(params.get("exceptionDetails")?),
        "Runtime.consoleAPICalled" if params.get("type")? == "error" => params
            .get("args")?
            .as_array()?
            .iter()
            .filter_map(|arg| {
                let one = arg.get("value").or_else(|| arg.get("description"))?;
                Some(one.as_str().map_or_else(|| one.to_string(), str::to_owned))
            })
            .collect::<Vec<_>>()
            .join(" "),
        "Log.entryAdded" if params.pointer("/entry/level")? == "error" => {
            let url = params.pointer("/entry/url").and_then(Value::as_str).unwrap_or_default();
            // Chrome asks for this by itself.
            if url.ends_with("/favicon.ico") {
                return None;
            }
            format!("{} {url}", params.pointer("/entry/text")?.as_str()?)
        }
        _ => return None,
    };
    Some(text.chars().take(1000).collect())
}

/// Throw away profiles that a crash left. Only one job runs at a time, so none of them is in use.
pub fn tidy(profiles: &Path) {
    if profiles.exists()
        && let Err(e) = std::fs::remove_dir_all(profiles)
    {
        log::line(format!("Could not delete {}: {e}", profiles.display()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_have_the_numbers_of_windows() -> Result<()> {
        assert_eq!((key("w")?.number, key("w")?.code.as_str()), (87, "KeyW"));
        assert_eq!((key("1")?.number, key("F11")?.number), (49, 122));
        assert!(key("PrintScreen").is_err() && key("F13").is_err() && key("").is_err());
        Ok(())
    }
}
