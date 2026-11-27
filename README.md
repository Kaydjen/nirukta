# nirukta

A small Windows tray app. On a global hotkey it translates the selected text or a screen region with Google Gemini and shows the answer in a popup that never takes focus. It can also proofread your own text and paste the correction back.

- **Translate** (`Ctrl+Alt+T`): a single word gives a dictionary card (headword, senses, examples, notes); a phrase gives a natural, non-literal translation with short notes. Default target language: Russian.
- **Region** (`Ctrl+Alt+S`): drag a rectangle anywhere on the screen; the text in it is read and translated. `Esc` cancels.
- **Proofread** (`Ctrl+Alt+P`): fixes spelling and grammar of the selection in its own language; the popup shows the corrected text with the changes marked and a **Replace** button that pastes it over the selection.
- The popup has a follow-up question field, a language menu, Copy and Pin. `Esc` closes it.
- The clipboard is restored after the selection is read and after Replace, and nothing is written to the Windows clipboard history.
- Idle cost: about 7 MB and 0% CPU while hidden.

## Build and run

Needs Windows 10/11 and the Rust toolchain (MSVC).

```
cargo build --release
target\release\nirukta.exe
```

The app lives in the tray (right-click the icon: **Settings**, **Open config**, **Reload**, **Quit**). On the first run it writes a commented config file and registers the hotkeys. It needs a file with Gemini API keys (see below) before it can translate.

If another instance is already running, a second start exits with a message.

## Settings window

Tray menu **Settings** (or `nirukta settings open`) opens a normal dark window with five pages. Every change is written to `config.toml` after 300 ms and applied by the same hot reload as a hand edit; comments, key order and keys nirukta does not know stay in the file. Closing the window destroys it, so it costs no memory while closed.

- **Hotkeys**: click a field and press the combination. It needs a modifier, must differ from the other two, and the system may refuse it if another app holds it; the reason shows under the field. While a field listens, the global hotkeys step aside so that the combination reaches the window; `Esc` cancels.
- **Popup**: a corner picker, the side-bar layout (`def`, `left`, `right`, `allright`), "bars always visible", max width, max height, opacity and margin.
- **Motion**: when the bars appear and hide, the slide time, and the auto-hide time (0 = never).
- **Language**: the default target, chosen from `[language] choices`.
- **Engine**: the model chain (order, remove, add by name), thinking level, the keys file (type a path or **Browse**) and the timeout.

Sliders have a two-tone track: the recommended range is bright, the rest is dim, and so is the number next to it. A value may leave the recommended range, down to a hard floor (opacity 10 %, popup sizes 200 px). The ranges live in one table, `SLIDERS` in `crates/nirukta-core/src/settings.rs`. **Reset to defaults** on each page restores that page's keys.

## Configuration

Location: `%APPDATA%\nirukta\config.toml` (created with comments on first run). Saved changes are applied at once, no restart. A broken file is ignored (the last good settings stay) and the error goes to the log. Start with `nirukta --config <path>` to use another file; an instance started this way keeps its `usage.json` next to that file and has its own command pipe.

| Key | Default | Meaning |
|---|---|---|
| `[hotkeys]` `translate` | `"Ctrl+Alt+T"` | Selected word -> dictionary card, phrase -> translation. Modifiers: Ctrl, Alt, Shift, Win. Keys: A-Z, 0-9, F1-F24, Space, Enter, Tab, Esc, arrows... The three hotkeys must differ. |
| `region` | `"Ctrl+Alt+S"` | Drag a screen region and translate its text. |
| `proofread` | `"Ctrl+Alt+P"` | Proofread the selection, with Replace. |
| `[popup]` `corner` | `"bottom-right"` | `top-left`, `top-right`, `bottom-left` or `bottom-right`. |
| `margin_px` | `16` | Gap between the popup and the screen edge. |
| `max_width` | `460` | Popup width limit, logical px (above 0). |
| `max_height` | `520` | Popup height limit; longer answers scroll (above 0). |
| `opacity` | `0.68` | Glass opacity, 0.1 to 1.0. |
| `layout` | `"def"` | Placement of the side bars: `def`, `left`, `right`, `allright`. |
| `bars_always_visible` | `false` | Keep the side bars visible instead of revealing them on hover. |
| `reveal_ms` | `150` | Hover time before a bar slides in. |
| `hide_delay_ms` | `250` | Time after the cursor leaves before a bar slides out. |
| `anim_ms` | `220` | Slide time of a bar. |
| `auto_hide_s` | `0` | Seconds until the popup hides itself; `0` = never. A pinned popup ignores it. |
| `[language]` `target` | `"ru"` | Language code of the answers. |
| `choices` | `["ru","en","pl","uk","de"]` | Codes offered by the popup's language menu (at least one). |
| `[engine]` `endpoint` | `"https://generativelanguage.googleapis.com"` | Gemini API base URL. |
| `keys_file` | `""` | Path of the keys file; empty = not configured (the popup says so). |
| `models` | `["gemini-3-flash-preview","gemini-3.6-flash","gemini-3.1-flash-lite"]` | Models tried in order when one fails, is overloaded or is out of quota. |
| `thinking_level` | `"minimal"` | Gemini thinking level. Models that accept only `low` get `low` automatically. |
| `timeout_s` | `30` | Seconds to wait for one model before moving on (above 0). |
| `prompts_dir` | not set | Folder with prompt files that replace the built-in ones (see below). |
| `[log]` `level` | `"info"` | `off`, `error`, `warn`, `info`, `debug`, `trace`. |

### Keys file

A JSON file with a list of Gemini API keys; they are used round robin, and a key that runs out of quota for a model is skipped for the rest of the day:

```json
{"keys": ["AIza...", "AIza..."]}
```

Put the path in `keys_file` (in TOML use single quotes for Windows paths: `'C:\keys\gemini.json'`). The file is only read, never copied or logged. Note that free-tier quota is counted per project, not per key.

### Prompt overrides

Set `prompts_dir` to a folder with any of `lookup.md`, `translate.md`, `proofread.md`, `region.md`; a missing or empty file keeps the built-in prompt. Inside a prompt, `{target_lang}` is replaced by the language code and `{target_lang_name}` by its English name. The answer must be written in sections, each opened by a line holding only its tag:

```
[[translation]]
the translated text
[[notes]]
- short remarks
```

The built-in section names are: lookup `headword`, `senses`, `examples`, `notes`; translate `translation`, `notes`; proofread `corrected`, `changes`; region `source`, `translation`. Proofread needs `corrected` for Replace.

## Commands for the running app

`nirukta <command>` talks to the running instance over a named pipe and prints a JSON reply. Mostly for tests and scripts.

```
nirukta [--config <path>] state                  everything the app knows (phase, sections, popup, engine usage, process cost)
nirukta translate | proofread                    same as the hotkeys (use the current selection)
nirukta region [x,y,w,h]                         the region mode; with a rectangle (screen px) it skips the drag
nirukta replace                                  paste the finished proofread over the selection
nirukta followup <text>                          ask a follow-up question on the shown answer
nirukta lang <code>                              switch the answer language and re-run
nirukta copy                                     copy the answer text
nirukta pin on|off                               keep the popup open
nirukta shot <file.png>                          save a screenshot of the popup area
nirukta hide                                     close the popup
nirukta settings open | close                    open or close the settings window
nirukta settings shot <file.png>                 save a screenshot of the settings window
nirukta quit                                     stop the app
```

## Tests

```
cargo test --workspace
```

runs the unit and integration tests; they use a fake Gemini server (`crates/nirukta-mock`, also runnable alone: `nirukta-mock [--port N] [--script file.json]`, first output line is its address) and never touch the desktop.

Desktop end-to-end tests press real hotkeys, drive Notepad and Edge, move the mouse and use the clipboard, so they are ignored by default. They need an unlocked desktop and take over the keyboard and mouse while they run:

```
cargo test -p nirukta-app --test e2e_desktop -- --ignored --test-threads=1
```

`NIRUKTA_BIN` points them at another build (for example the release exe). A live run against the real Gemini API (about 5 calls) is `zz_live_gemini` in the same file; it does nothing unless `NIRUKTA_LIVE_KEYS` holds the keys file path (`NIRUKTA_LIVE_OUT` and `NIRUKTA_LIVE_SHOTS` set where the record and the screenshots go).

## Files and logs

- Config: `%APPDATA%\nirukta\config.toml`
- Request counters of the day: `%LOCALAPPDATA%\nirukta\usage.json`
- Logs: `%LOCALAPPDATA%\nirukta\logs\nirukta.log.<date>` (daily files; `NIRUKTA_LOG_DIR` overrides the folder). Raise `[log] level` to `debug` to see every request and model attempt.

## Known limits

- Windows only for now; the platform code is isolated for a later Linux port.
- Needs your own Gemini API keys. On the free tier the daily quota of the Flash models is small (about 20 requests per model per project) and the per-minute pace is shared, so a long burst can exhaust every model; the popup then says so and offers to open the config.
- A selection is read by sending Ctrl+C to the focused window, so apps that do not copy on Ctrl+C give "nothing selected". Region mode works on what is on screen instead.
- The popup is a topmost window; it may not appear over exclusive-fullscreen games (borderless windowed mode is the safe choice).
- Answer quality depends on the model that answered; the built-in prompts are not tuned yet.
