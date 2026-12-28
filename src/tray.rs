//! The icon next to the clock, and its menu.

use crate::{VERSION, agent::Agent, install, log, update, win};
use anyhow::Result;
use std::{
    path::PathBuf,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tray_icon::{
    Icon, TrayIconBuilder,
    menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

/// What the menu shows. It is drawn again only when this changes.
#[derive(Clone, PartialEq, Default)]
struct Shown {
    busy: Option<String>,
    paused: bool,
    friends: Vec<String>,
    update: Option<String>,
}

fn icon(busy: bool) -> Result<Icon> {
    const SIZE: usize = 32;
    let back = if busy { [214, 96, 40, 255] } else { [38, 92, 160, 255] };
    let mut rgba = Vec::with_capacity(SIZE * SIZE * 4);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let edge = |v: usize| 5usize.saturating_sub(v.min(SIZE - 1 - v));
            let outside = edge(x).pow(2) + edge(y).pow(2) > 25;
            // Three bars that grow.
            let bar = [(7, 19), (14, 13), (21, 7)].iter().any(|(left, top)| (*left..left + 5).contains(&x) && (*top..26).contains(&y));
            rgba.extend(if outside { [0; 4] } else if bar { [255; 4] } else { back });
        }
    }
    Ok(Icon::from_rgba(rgba, 32, 32)?)
}

/// Do something that may show a window, without holding up the menu.
fn aside(what: impl FnOnce() -> Result<()> + Send + 'static) {
    std::thread::spawn(move || {
        if let Err(e) = what() {
            log::line(format!("{e:#}"));
            win::say(&format!("That did not work: {e:#}"));
        }
    });
}

/// Show the icon until somebody quits.
pub fn show(agent: &Arc<Agent>, folder: PathBuf) -> Result<()> {
    let line = PredefinedMenuItem::separator;
    let status = MenuItem::new("", false, None);
    let stop = MenuItem::new("Stop this benchmark", false, None);
    let pair = MenuItem::new("Pair a computer…", true, None);
    let forget = MenuItem::new("", false, None);
    let pause = CheckMenuItem::new("Pause", true, false, None);
    let login = CheckMenuItem::new("Start when I log in", true, win::starts_at_login(), None);
    let firewall = MenuItem::new("Allow through the firewall…", true, None);
    let renew = MenuItem::new("Check for updates", true, None);
    let journal = MenuItem::new("Open the log", true, None);
    let remove = MenuItem::new("Uninstall…", true, None);
    let quit = MenuItem::new("Quit", true, None);
    let menu = Menu::with_items(&[
        &status, &stop, &line(), &pair, &forget, &line(), &pause, &login, &firewall, &line(), &renew, &journal, &remove, &quit,
    ])?;
    let tray = TrayIconBuilder::new().with_menu(Box::new(menu)).with_icon(icon(false)?).with_tooltip("Winbench").build()?;

    let ending = Arc::new(AtomicBool::new(false));
    let mut shown = None;
    win::messages(|| {
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            let chosen = event.id();
            let (agent, ending) = (agent.clone(), ending.clone());
            if chosen == stop.id() {
                agent.stop();
            } else if chosen == pair.id() {
                aside(move || {
                    let code = agent.new_code()?;
                    win::say(&format!(
                        "The code is\n\n{code}\n\nOn the other computer, run \"winbenchctl pair\" and type it there. It works \
                         for ten minutes and for one computer.\n\nThat computer can then run benchmarks here. Give the \
                         code to nobody else."
                    ));
                    Ok(())
                });
            } else if chosen == forget.id() {
                aside(move || {
                    if win::ask("Forget every paired computer?\n\nThey can't run benchmarks here until you pair them again.") {
                        agent.forget_friends()?;
                    }
                    Ok(())
                });
            } else if chosen == pause.id() {
                agent.paused.store(pause.is_checked(), Ordering::Relaxed);
            } else if chosen == login.id() {
                let on = login.is_checked();
                aside(move || win::start_at_login(on.then(install::program).transpose()?.as_ref().map(|p| p.as_os_str())));
            } else if chosen == firewall.id() {
                aside(|| {
                    if !win::let_through() {
                        win::let_me_through(&install::program()?.display().to_string())?;
                    }
                    win::say("Winbench is through the firewall, for computers on your own network.");
                    Ok(())
                });
            } else if chosen == renew.id() {
                let folder = folder.clone();
                aside(move || new_version(&agent, &folder, &ending));
            } else if chosen == journal.id() {
                let file = folder.join("winbench.log");
                aside(move || Ok(Command::new("notepad").arg(file).spawn().map(drop)?));
            } else if chosen == remove.id() {
                aside(move || {
                    if win::ask("Uninstall Winbench?") {
                        agent.stop();
                        install::uninstall()?;
                        ending.store(true, Ordering::Relaxed);
                    }
                    Ok(())
                });
            } else if chosen == quit.id() {
                ending.store(true, Ordering::Relaxed);
            }
        }

        let now = Shown {
            busy: agent.busy(),
            paused: agent.paused.load(Ordering::Relaxed),
            friends: agent.friends(),
            update: agent.update().map(|u| u.version.to_string()),
        };
        if shown.as_ref() != Some(&now) {
            let state = match &now {
                Shown { busy: Some(who), .. } => format!("a benchmark for {who} is running"),
                Shown { paused: true, .. } => "paused".to_owned(),
                Shown { friends, .. } if friends.is_empty() => "not paired yet".to_owned(),
                _ => "ready".to_owned(),
            };
            status.set_text(format!("Winbench {VERSION}: {state}"));
            stop.set_enabled(now.busy.is_some());
            forget.set_enabled(!now.friends.is_empty());
            forget.set_text(if now.friends.is_empty() {
                "No paired computers".to_owned()
            } else {
                format!("Forget {}…", now.friends.join(", "))
            });
            renew.set_text(now.update.as_ref().map_or("Check for updates".to_owned(), |v| format!("Install version {v}…")));
            let hint = now.update.as_ref().map(|v| format!(". Version {v} is ready to install")).unwrap_or_default();
            let drawn = icon(now.busy.is_some()).and_then(|icon| Ok(tray.set_icon(Some(icon))?));
            if let Err(e) = drawn.and_then(|()| Ok(tray.set_tooltip(Some(format!("Winbench: {state}{hint}")))?)) {
                log::line(format!("The tray icon did not change: {e:#}"));
            }
            shown = Some(now);
        }
        !ending.load(Ordering::Relaxed)
    })
}

/// Install the version that waits, or look for one.
fn new_version(agent: &Agent, folder: &std::path::Path, ending: &AtomicBool) -> Result<()> {
    if agent.update().is_none() {
        match update::fetch(folder)? {
            Some(ready) => agent.set_update(ready),
            None => win::say(&format!("Winbench {VERSION} is the newest version.")),
        }
    }
    let Some(ready) = agent.update() else { return Ok(()) };
    if agent.busy().is_some() {
        win::say("A benchmark is running. Install the new version when it has ended.");
    } else if win::ask(&format!(
        "Install Winbench {}?\n\nYou have {VERSION}. What is new is on github.com/j-tucc/winbench/releases.",
        ready.version
    )) {
        install::update(&ready.file)?;
        ending.store(true, Ordering::Relaxed);
    }
    Ok(())
}
