//! Starts the Chrome that is installed, with a profile of its own, and speaks to it.

use crate::wire::Job;
use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    process::{Child, Command},
    sync::{mpsc, oneshot},
    time::{sleep, timeout},
};
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};

/// Where Chrome is, if it is installed.
pub fn installed() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("WINBENCH_CHROME") {
        return Some(path.into()).filter(|p: &PathBuf| p.is_file());
    }
    let places: Vec<PathBuf> = if cfg!(windows) {
        ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
            .iter()
            .filter_map(std::env::var_os)
            .map(|folder| Path::new(&folder).join("Google/Chrome/Application/chrome.exe"))
            .collect()
    } else if cfg!(target_os = "macos") {
        vec!["/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into()]
    } else {
        vec!["/usr/bin/google-chrome".into()]
    };
    places.into_iter().find(|p| p.is_file())
}

/// Every argument is written here. A job only says which of them it wants.
fn arguments(job: &Job, profile: &Path) -> Vec<String> {
    let mut all: Vec<String> = [
        "--remote-debugging-port=0",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-extensions",
        "--disable-component-update",
        "--disable-background-networking",
        "--disable-sync",
        "--disable-search-engine-choice-screen",
        "--disable-session-crashed-bubble",
        "--hide-crash-restore-bubble",
        "--disable-infobars",
        // Another window in front must not make the page wait.
        "--disable-background-timer-throttling",
        "--disable-backgrounding-occluded-windows",
        "--disable-renderer-backgrounding",
        // The rest are models for Chrome's own helpers, which it would fetch anew into every profile.
        "--disable-features=CalculateNativeWinOcclusion,Translate,OptimizationGuideModelDownloading,\
         OptimizationHints,OptimizationHintsFetching,OptimizationTargetPrediction,OptimizationGuideOnDeviceModel",
        "--disable-default-apps",
        "--disable-domain-reliability",
        "--no-pings",
        "--allow-pre-commit-input",
        "--window-position=0,0",
    ]
    .map(str::to_owned)
    .into();
    all.push(format!("--user-data-dir={}", profile.display()));
    all.push(format!("--window-size={},{}", job.width, job.height));
    if let Some(scale) = job.scale {
        all.push(format!("--force-device-scale-factor={scale}"));
    }
    for (wanted, argument) in [
        // Nothing will read the files of the page again, so do not write them down. 1 is the least there is.
        (job.warm == 0 && !job.until_closed && job.keep.is_none(), "--disk-cache-size=1"),
        (!job.sound, "--mute-audio"),
        (job.uncapped, "--disable-gpu-vsync"),
        (job.uncapped, "--disable-frame-rate-limit"),
        (job.exact_gpu_times, "--enable-webgpu-developer-features"),
        (job.software_webgpu, "--enable-unsafe-webgpu"),
        (job.software_webgpu, "--use-webgpu-adapter=swiftshader"),
        // Keep a test on a Mac from asking for the user's keychain.
        (cfg!(target_os = "macos"), "--use-mock-keychain"),
    ] {
        if wanted {
            all.push(argument.to_owned());
        }
    }
    // A window without tabs or an address bar.
    all.push("--app=about:blank".to_owned());
    all
}

type Waiting = Arc<Mutex<Option<HashMap<u64, oneshot::Sender<Result<Value>>>>>>;

/// Something that Chrome says without being asked.
pub struct Event {
    pub method: String,
    pub params: Value,
}

/// How to ask Chrome for something. Copies speak to the same Chrome.
#[derive(Clone)]
pub struct Line {
    out: mpsc::UnboundedSender<Message>,
    waiting: Waiting,
    next: Arc<AtomicU64>,
    session: Option<String>,
}

impl Line {
    pub async fn ask(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let (Some(session), Some(message)) = (&self.session, message.as_object_mut()) {
            message.insert("sessionId".into(), json!(session));
        }
        let (done, answer) = oneshot::channel();
        self.waiting
            .lock()
            .map_err(|_| anyhow!("Chrome's line is broken"))?
            .as_mut()
            .context("Chrome has closed")?
            .insert(id, done);
        self.out.send(Message::text(message.to_string())).ok().context("Chrome has closed")?;
        answer.await.context("Chrome has closed")?.with_context(|| method.to_owned())
    }

    /// Run JavaScript in the page and wait for what it gives.
    pub async fn evaluate(&self, expression: &str) -> Result<Value> {
        let answer = self
            .ask(
                "Runtime.evaluate",
                json!({ "expression": expression, "awaitPromise": true, "returnByValue": true, "userGesture": true }),
            )
            .await?;
        if let Some(thrown) = answer.get("exceptionDetails") {
            bail!("{}", exception(thrown));
        }
        Ok(answer.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }
}

/// What was thrown, in words.
pub fn exception(details: &Value) -> String {
    ["/exception/description", "/exception/value", "/text"]
        .iter()
        .find_map(|path| details.pointer(path))
        .map_or_else(|| details.to_string(), |v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
}

pub struct Chrome {
    child: Child,
    /// To the browser as a whole.
    pub browser: Line,
    /// To the page.
    pub page: Line,
    pub target: String,
    pub events: mpsc::UnboundedReceiver<Event>,
}

impl Chrome {
    pub async fn start(job: &Job, profile: &Path) -> Result<Self> {
        let path = installed().context("Chrome is not installed")?;
        // The file is left from the run before, and would lead to a browser that is gone.
        let ports = profile.join("DevToolsActivePort");
        if ports.exists() {
            std::fs::remove_file(&ports)?;
        }
        // What Chrome keeps for a moment goes with the profile too, and not to the user's own folder for that.
        let passing = profile.join("Temp");
        std::fs::create_dir_all(&passing)?;
        let mut child = Command::new(path)
            .args(arguments(job, profile))
            .envs(["TEMP", "TMP", "TMPDIR"].map(|name| (name, &passing)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("could not start Chrome")?;
        let address = timeout(Duration::from_secs(60), async {
            loop {
                if let Some(status) = child.try_wait()? {
                    bail!("Chrome closed as it started ({status})");
                }
                let text = tokio::fs::read_to_string(&ports).await.unwrap_or_default();
                if let Some((port, path)) = text.split_once('\n')
                    && let (Ok(port), path) = (port.trim().parse::<u16>(), path.trim())
                    && path.starts_with('/')
                {
                    return Ok(format!("ws://127.0.0.1:{port}{path}"));
                }
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .context("Chrome did not start within a minute")??;
        let (browser, events) = connect(&address).await?;
        let (page, target) = timeout(Duration::from_secs(20), attach(&browser))
            .await
            .context("Chrome opened no window")??;
        Ok(Self { child, browser, page, target, events })
    }

    /// Whether the page's window is still there.
    pub async fn is_open(&self) -> bool {
        let targets = self.browser.ask("Target.getTargets", json!({})).await.unwrap_or_default();
        let targets = targets.get("targetInfos").and_then(Value::as_array);
        targets.into_iter().flatten().any(|t| t.get("targetId").and_then(Value::as_str) == Some(&self.target))
    }

    /// Close it as a person would, so that it writes its caches, and end it if that takes too long.
    pub async fn close(mut self) {
        let _ = timeout(Duration::from_secs(5), self.browser.ask("Browser.close", json!({}))).await;
        if timeout(Duration::from_secs(15), self.child.wait()).await.is_err() {
            let _ = self.child.kill().await;
        }
    }
}

async fn attach(browser: &Line) -> Result<(Line, String)> {
    loop {
        let targets = browser.ask("Target.getTargets", json!({})).await?;
        let page = targets
            .get("targetInfos")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|t| t.get("type").and_then(Value::as_str) == Some("page"))
            .and_then(|t| t.get("targetId")?.as_str());
        if let Some(target) = page {
            let attached = browser.ask("Target.attachToTarget", json!({ "targetId": target, "flatten": true })).await?;
            let session = attached.get("sessionId").and_then(Value::as_str).context("no session")?.to_owned();
            return Ok((Line { session: Some(session), ..browser.clone() }, target.to_owned()));
        }
        sleep(Duration::from_millis(50)).await;
    }
}

async fn connect(address: &str) -> Result<(Line, mpsc::UnboundedReceiver<Event>)> {
    let config = WebSocketConfig::default().max_message_size(Some(256 << 20)).max_frame_size(Some(256 << 20));
    let (socket, _) = tokio_tungstenite::connect_async_with_config(address, Some(config), true).await?;
    let (mut write, mut read) = socket.split();
    let (out, mut outgoing) = mpsc::unbounded_channel::<Message>();
    let (tell, events) = mpsc::unbounded_channel();
    let waiting: Waiting = Arc::new(Mutex::new(Some(HashMap::new())));
    let line = Line { out, waiting: waiting.clone(), next: Arc::new(AtomicU64::new(1)), session: None };
    tokio::spawn(async move {
        while let Some(message) = outgoing.recv().await {
            if write.send(message).await.is_err() {
                break;
            }
        }
    });
    tokio::spawn(async move {
        while let Some(Ok(message)) = read.next().await {
            let Ok(text) = message.to_text() else { continue };
            let Ok(mut value) = serde_json::from_str::<Value>(text) else { continue };
            if let Some(id) = value.get("id").and_then(Value::as_u64) {
                let done = waiting.lock().ok().and_then(|mut w| w.as_mut()?.remove(&id));
                let answer = match value.get("error") {
                    Some(error) => Err(anyhow!("{}", error.get("message").and_then(Value::as_str).unwrap_or("failed"))),
                    None => Ok(value.get_mut("result").map(Value::take).unwrap_or_default()),
                };
                if let Some(done) = done {
                    let _ = done.send(answer);
                }
            } else if let Some(method) = value.get("method").and_then(Value::as_str) {
                let method = method.to_owned();
                let params = value.get_mut("params").map(Value::take).unwrap_or_default();
                let _ = tell.send(Event { method, params });
            }
        }
        // Whoever still waits is told that Chrome has gone.
        if let Ok(mut waiting) = waiting.lock() {
            *waiting = None;
        }
    });
    Ok((line, events))
}
