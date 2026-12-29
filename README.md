# Winbench

Runs browser benchmarks on a Windows PC for another computer on the same network. You develop on a Mac, and want to know how fast your page is on a real PC, without giving anyone remote control of it.

- **`winbench.exe`** runs on the PC, in the tray. It opens the page in the Chrome that is installed there, with a new profile, and sends the numbers back.
- **`winbenchctl`** runs on your computer. It finds the PC, pairs with it and sends it jobs.

## On the PC

1. Download `winbench.exe` from [the latest release](https://github.com/j-tucc/winbench/releases/latest) and open it. It is not signed, so Windows warns: choose **More info**, then **Run anyway**.
2. Choose **Yes** to install it. It goes into `%LOCALAPPDATA%\Winbench`, for your user only, and starts when you log in.
3. Allow the change that Windows asks about. It adds a firewall rule for ports 47810 and 47811 (UDP), for computers on the same network.
4. Right-click the tray icon and choose **Pair a computer…** to see a code.

The icon turns orange while a benchmark runs. The menu can stop it, pause Winbench, forget the paired computers and uninstall it.

## On your computer

```sh
cargo build
target/debug/winbenchctl find    # the PCs that run Winbench
target/debug/winbenchctl pair    # asks for the code
target/debug/winbenchctl info    # what the PC is
target/debug/winbenchctl run job.json --port 5173 > report.json
```

`--port` is that of the server on your computer that has the page. It may listen on localhost only: the browser on the PC reaches it through Winbench's own connection, and sees the page on `127.0.0.1`. That also makes it a secure context, which WebGPU needs.

## Use a page yourself

```sh
target/debug/winbenchctl open "/?test" --port 5173
```

This opens the page on the PC and leaves it open until you close its window. The command ends then, and so does the page if the command, your computer or the network ends first. `--fullscreen` fills the screen. It needs version 0.2.0 on both computers. 
The profile is new each time and deleted afterwards, so the page finds nothing that it saved before, and Windows compiles its shaders anew. `--keep my-game` keeps a profile of that name on the PC for the next time.

`run` takes `--keep` too, for a quick look at a build. Its first run is then cold only if there is no such profile yet, and the report says which it was. Without `--keep`, every benchmark starts with a new profile.

## Sound

A page is silent unless the command says `--sound`, which both `open` and `run` take. A job file cannot turn it on.

## A job

```json
{
  "path": "/?bench",
  "script": "await winbench.key.down('w'); const frames = await winbench.frames(600); await winbench.key.up('w'); return frames",
  "width": 1920,
  "height": 1080,
  "cold": 1,
  "warm": 3
}
```

| Field | Meaning | Without it |
| --- | --- | --- |
| `path` | The page on your server | |
| `script` | The body of an async function that runs in the page once it has loaded. What it returns, as JSON, is the result | |
| `width`, `height` | The size of the page, in CSS pixels | 1920 × 1080 |
| `fullscreen` | Fill the screen instead | `false` |
| `scale` | Device pixels to a CSS pixel | what Windows is set to |
| `cold` | Runs with a new profile each | 1 |
| `warm` | Runs after those, with the profile of the last one | 0 |
| `uncapped` | Do not wait for the monitor | `false` |
| `exact_gpu_times` | WebGPU timestamps that are not rounded to 0.1 ms | `false` |
| `software_webgpu` | Draw WebGPU on the processor | `false` |
| `timeout` | The most seconds for one run | 300 |

| `until_closed` | Leave the page open for a person, until they close its window. It has one run, no script and no `timeout`, and fills the desktop | `false` |
| `keep` | The name of a profile to keep on the PC and use again. Needs `cold` to be 1 | |

In the page, a script has:

- `winbench.key.down(key)`, `.up(key)` and `.press(key)`: letters, digits, `F1` to `F12`, `Space`, `Enter`, `Escape`, `Tab`, `Backspace`, the arrows, `Shift`, `Control` and `Alt`
- `winbench.mouse.move(x, y)`, `.down(x, y, button)`, `.up(x, y, button)` and `.wheel(x, y, dx, dy)`
- `winbench.frames(count)`: the milliseconds between that many frames
- `winbench.picture(name)`: sends a picture of the page, which `winbenchctl` puts in `--out`
- `winbench.log(...)`: says something while the benchmark runs

The report has the machine, its monitor and power plan and, for each run, how busy the processor was just before, Chrome's version, the graphics card and driver, the size and WebGPU adapter that the page really had, errors in the page, and your result.

**Cold is only as cold as Chrome.** A graphics driver keeps shaders of its own outside the profile, and Winbench does not clear those.

## What it writes to the PC

Each profile, with Chrome's temporary files, is one folder in `%LOCALAPPDATA%\Winbench\profiles`, and is deleted when its last run ends. If Chrome or the PC crashes, it is deleted before the next job. Pictures and reports are sent, and never written there.

The exception is a page that was opened or run with `--keep`: its profile stays in `%LOCALAPPDATA%\Winbench\kept`, in a folder of its name, until you delete that folder or uninstall Winbench.

Chrome fetches no components or models of its own. Without warm runs it also does not cache the files of the page, because nothing would read them. `profile_bytes` in the report is what a run left in its profile, and `profile_parts` says where most of that was.

Between jobs there is only the program, its key, the paired computers, a log of at most a megabyte, and an update if one waits. `winbenchctl info` lists them under `kept`, with their sizes.

## What a paired computer can do

- It can open pages of its own server in a new Chrome profile, run JavaScript in them, and press keys and take pictures there.
- It can't start other programs, choose Chrome's arguments, open files or other addresses, or see your own Chrome profile or the rest of the screen. A script has the powers of any web page, no more.

Both sides have a key and know each other's. The connection is QUIC with TLS 1.3, and the code pairs them through SPAKE2, so somebody who listens learns nothing, and somebody who guesses has three tries.

## Updates

Winbench looks for a new release when it starts and every six hours, though not during a benchmark. It downloads the release, checks its hash, and installs it only once you choose **Install version …** in the tray menu.

`winbench.exe` is built by [GitHub Actions](.github/workflows/release.yml) from the tagged source. To check that: `gh attestation verify winbench.exe --repo j-tucc/winbench`.

## Working on it

`cargo test` runs the small tests. `cargo build && node tests/whole.mjs` runs both programs with a real Chrome, on Mac or Windows. On a Mac, the agent runs without its tray: `winbench --here --pair --folder /tmp/agent`.

To release, raise the version in `Cargo.toml`, commit, and push a tag such as `v0.2.0`.
