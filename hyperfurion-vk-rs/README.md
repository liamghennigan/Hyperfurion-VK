# hyperfurion-dictation

Live dictation into whatever app is focused. One binary. `Cargo.toml` has no dependencies.

The behavior this matches from Hyperfurion VK is the molten dictation take, not the assistant:

- The hotkey is Ctrl+Alt+V. A tap toggles listening. A hold (280 ms) talks until you let go.
- The microphone opens only while a take is running.
- On macOS the take streams to xAI's speech socket (`wss://api.x.ai/v1/stt`), the same one the Python app uses. The model is `grok-voice-transcribe-2.0` unless `[stt] model` says otherwise. The key is read at runtime from the voice-keyboard config (`~/.config/voice-keyboard/config.toml`, or `$XDG_CONFIG_HOME/voice-keyboard/config.toml`). It is not baked into the binary.
- Words show up while you speak. A revised tail is repaired in place with backspaces and new keystrokes. Linux and Windows still re-hear the take with the local Whisper model, which is Hyperfurion VK's `hold_commits` path.
- Text is real keystrokes in the focused app: uinput on Linux, SendInput on Windows, Quartz events on macOS.
- The hotkey is Ctrl+Alt+V. Assistant, read-aloud, and navigation are not in this binary.
- Enter is never pressed. Line breaks become spaces.
- A one-line status reports starting, listening, processing, the result, or an error.

There is no assistant in this binary. The session is the seam one could grow later: hotkey, microphone, speech, and keystrokes.

## Build

`cargo build --release` writes `target/release/hyperfurion-dictation`.

The build needs cmake, a C++ compiler, and curl. Those compile whisper.cpp and fetch the English tiny model, then both are linked into the binary. Running the program does not need them, and it does not need Python, Node, or a speech server.

On Linux the finished file links the system C library, libm, and libgcc_s. libstdc++ and whisper.cpp are inside the binary. It does not link libasound: the microphone is the kernel ALSA device.

Windows uses the system waveIn, a low-level keyboard hook, and SendInput. macOS uses AudioQueue, an event tap, and Quartz Unicode events. Those frameworks ship with the operating system. The tap and the typed events need Accessibility permission.

## What is inside, and why

| Piece | Why it is here |
| --- | --- |
| Rust standard library | The whole program. |
| whisper.cpp, compiled by `build.rs` | The speech model. It is not a Cargo dependency. |
| `ggml-tiny.en-q5_1` | English recognition, baked into the binary. |
| libc, and on Windows `user32` / `winmm` | The operating system. |
| CoreFoundation, CoreGraphics, AudioToolbox | The macOS operating system. |
| libstdc++ / libc++ | whisper.cpp is C++. On Linux libstdc++ is linked statically when the compiler provides a static archive. |
| rustls and webpki-roots | The speech socket. It checks the server with a static root set and does not call the platform trust API. |

Audio, hotkeys, and typing still go through the operating system. The speech socket is the only Cargo dependency, and it does not use Security.framework.

## Checks

Shared logic (the molten engine, the hotkey, the repair loop, and the text helpers) has unit tests. `cargo test` runs them. This environment built and tested Linux. The workflow in `.github/workflows/ci.yml` compiles macOS, Linux, and Windows. Those macOS and Windows compiles have not run yet, so this does not claim a take was dictated on either system.
