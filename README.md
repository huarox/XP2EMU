# XP2EMU

An X-Pro2 board for the XPP emulator in [justjake/fujimod](https://github.com/justjake/fujimod). Everything below the line is upstream's README.

## What the X-Pro2 board does today

| Area | State |
| --- | --- |
| Boot ROM phase | The real X-Processor Pro boot ROM loads `ffsys.bin` and `ffboot.bin` from an emulated FAT32 card, including fragmented files (`xpp_rom_start --fragment`). |
| Cold start from SD | Stock 5.11 reaches the REC screen. |
| Live view | The live-view plane, AE and the HUD draw on the 960x640 panel. The scene is one flat color for now. |
| Keys | Named key map (`examples/xpro2-511-keys.json`), `--key-at` presses by name (for example the Q menu), and a browser console (`xpp_console`). |
| EVF and OVF | A VIEW MODE flick switches the firmware to the 1024x768 finder panel or the OVF overlay; output 0 follows it. |
| Not yet | Taking stills, dials, an eye sensor, playback from card files. |

## Running it

[AGENTS.md](AGENTS.md) is the full guide: setup, every flag, reading the output, known limits, and SD start cards.

### Before you start: what you need

No firmware is included. You need three things of your own:

1. **An X-Pro2 on firmware 5.11.** No other version is described. If your camera is older, update it to 5.11 with Fujifilm's official update first.
2. **A full flash dump of your own camera.** It is the 64 MiB image of its NOR flash. Fujifilm's update file alone is **not** enough: with only `--update FWUP0008.DAT`, the run reaches the shooting screen and then stops at "turn the power off and on again". The update has no camera data area (factory settings, calibration, language), so the firmware's start-up check fails. Getting a dump means running a read-only dump card on your camera; this repository doesn't include one.
3. **The `ffboot.bin` of an SD start card** for 5.11 (see AGENTS.md, section 6).

On Windows you also need the Visual Studio 2022 Build Tools, with `CMAKE` pointing at their CMake (AGENTS.md, Setup). The build patches the bundled Unicorn for MSVC by itself.

Expect slow runs: the shooting screen takes 10 to 15 minutes, with a silent stretch of about 5 minutes early on.

```sh
# Cold start of a card image to REC
cargo run --release -p fujimod-emulator-boot --example xpp_card_start --     --configuration xpro2-511 --overlay xpro2-511-rec --card ffboot.bin --flash flash-dump.bin     --poke-on abb298:1019f64:0c --instructions 1200000000 --out OUT

# Browser console with LCD and keys on 127.0.0.1:8640
cargo run --release -p fujimod-emulator-boot --example xpp_console --     --configuration xpro2-511 --overlay xpro2-511-rec     --card ffboot.bin --flash flash-dump.bin --poke-on abb298:1019f64:0c --port 8640
```

---

# FujiMod

This repo contains open source tooling that can help developers access camera
internals and work on mods. We’re gathering on the
[FujiHack.org Discord](https://discord.gg/UZXDktvAZP) to collaborate.

The FujiMod firmware modification itself is not yet open source, but we’re
working on it!

If you want to help by testing FujiMod firmware on your camera,
[head to fujimod.com](https://fujimod.com/). Due to copyright, we can’t distribute
ready-made builds of FujiMod since it’s based on the official firmware. Use the
search box on the site to find the download link from Fujifilm for your camera.
Then upload it to fujimod.com so we can build the mod for your camera.

Camera tools, emulation and firmware mods. The browser application lives in
[apps/web](apps/web/README.md), including its body definitions, patch
interpreter, runtime adapter and browser checks. The shared
[emulator UI](packages/emulator-ui/README.md) lives in `packages/emulator-ui/`.

Use `mise install`, then work in `apps/web`:

```sh
npm ci
npm --prefix packages/emulator-ui ci
cd apps/web
npm ci
npm test
npm run dev
```

The root `web-build`, `web-test` and `web-preview` mise tasks run from that
application directory. `web-test` runs both `@fujimod/emulator-ui` tests and the
web app tests through `apps/web`'s `npm test`. The Pages workflow builds
`apps/web` from approved main releases. Review branches do not deploy Pages.

## Rust libraries

The root Cargo workspace contains reusable implementation crates under `crates/`.
The `fujimod` facade exposes components through optional features; enable `usb`
for `fujimod::usb`. The [mod installation crate](crates/mod-install/README.md)
provides checked uploads and borrowed callback batches. The [USB crate](crates/usb/README.md) provides the initial
asynchronous service/debug protocol implementation.
The [catalog crates](crates/catalog/README.md) load caller-selected firmware
data: the reference catalog through `fujimod::catalog`, and the service
definitions USB uses through `fujimod::catalog_service`.
Enable the `emulator` feature for `fujimod::emulator`; execution, device models
and processor backends live in separate crates under `crates/emulator*`.
The Python package exposes the same execution core through `fujimod.emulator`.

External EXR II board composers can consume `fujimod_emulator_exr2_boot_serial::BootSerialBlocks::devices()` into their device graph. Register each `Some(Mapping)` window and attach each `None` entry as an unmapped event device; the returned devices share one serial state and coordinator.

`fujimod_emulator_devices::parts::nand::Nand` exports committed media through `committed_image()` and imports it into a fresh medium through `restore_committed()`. The caller supplies the board geometry and immutable base; import checks both geometry and base identity, then restores overlays, spare inputs, programmed pages and erased pages without CPU/controller/session state. Equivalent committed state produces deterministic bytes. The schema belongs to FujiMod, not a board-specific retained emulator format.

```sh
cargo test --workspace --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

Every member depends on `fujimod-workspace-hack`, which
[cargo-hakari](https://docs.rs/cargo-hakari) generates so that any package
selection builds third-party crates with the same features and reuses one
compiled copy. After adding or changing a dependency, run `mise run rust-hack`
(install the tool with `cargo install cargo-hakari --version 0.9.39 --locked`);
CI fails when the crate is out of date. `fujimod-unicorn-sys` compiles the
Unicorn C archive with no features, so every feature set, test and binary of
the CPU backend shares one archive per profile.

Development uses two profiles: `cargo test` builds the default debug profile,
and every optimized local build (`--release`, `scripts/python_extension.py`,
the emulator worker) shares `release`, which rebuilds in seconds: FujiMod
crates at opt-level 2 without LTO, incremental, with dependencies fully
optimized. `--profile dist` adds ThinLTO for published wheels and the web
emulator; it runs about 5% faster and links for about 40 seconds longer.

The core also builds for WebUSB. See the USB crate's
[Wasm checks](crates/usb/README.md#wasm-core-checks) for the JS-runtime tests;
the [JavaScript package](bindings/javascript/README.md) provides typed browser
APIs over the same core. Python in Pyodide uses the
[WebUSB adapter](bindings/python/PYODIDE.md) with that initialized module.

The [Python package](bindings/python/README.md) lives in `bindings/python/`.

Rust owns each browser USB device for the page's lifetime. Local sessions and
remote controllers are both clients of that one nusb owner, with one session
ownership lock. The browser end runs the Rust/Wasm exporter; JavaScript only
routes its network messages. Sharing attaches or detaches peers independently
of the physical connection. See [USB sharing](crates/usb-proxy/SHARING.md).

The JavaScript/Wasm package lives in `bindings/javascript/`. Binding crates are
members of this same workspace. Each directory owns its language package;
implementation crates remain independent of PyO3 and wasm-bindgen. The browser
application stays in `apps/web/` and consumes the JavaScript package as needed.

The [shared binding generator](bindings/generator/README.md) derives service
value wrappers, command/action factories, structured replies and language exports
from Rust declarations. Routine service features need only Rust code; shared
adapters handle execution and language boundaries.

## Continuous integration

See [CI.md](CI.md) for the required checks, local commands, coverage reports and
the distinction between public tests and firmware-dependent rehearsals.
