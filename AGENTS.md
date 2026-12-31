# AGENTS.md: running the X-Pro2 board

A guide for an AI agent (or a person) who has to build this emulator, run X-Pro2 firmware on it, read what it prints, and prepare an SD card that starts a camera.

This repository ships **no firmware, no flash dumps, no boot ROM and no serial numbers**. Everything the emulator executes comes from files the user already owns. Never add such files to the repository: `*.bin`, `*.DAT`, dumps, or bytes copied from them.

## 1. Setup

### Dependencies

- Rust (stable, edition 2024 or newer), via `rustup`.
- CMake and a C compiler. They build the pinned Unicorn submodule.
  - On Windows, use the Visual Studio 2022 Build Tools ("Desktop development with C++"). Their CMake is not on `PATH` by default; point Cargo at it:
    ```powershell
    $env:CMAKE = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe"
    ```
  - On Linux and macOS, use the system CMake with gcc or clang.
- Python 3, only for `osd_objlog.py`.
- Git, with submodules.

### Clone and build

```sh
git clone --recurse-submodules https://github.com/huarox/XP2EMU.git
cd XP2EMU
cargo build --release -p fujimod-emulator-boot --example xpp_card_start
```

The binary lands in `target/release/examples/xpp_card_start` (`.exe` on Windows). The first build compiles Unicorn and takes several minutes.

Things to know about the build:

- **The catalog is compiled in.** `crates/catalog/build.rs` bundles the JSON under `catalog/` into the binary. After editing `catalog/soc/xpp/soc.json` or a body file, rebuild before running.
- **A running binary is locked on Windows.** The linker fails with `LNK1104` while any process runs that exe. Run a copy of the exe (for example `copy xpp_card_start.exe my-run.exe`), so rebuilds keep working.
- **Windows MSVC and Unicorn: handled by the build.** The pinned Unicorn uses the GCC atomic builtins `__atomic_fetch_or` and `__atomic_load_n`, which MSVC does not provide. On an MSVC target, `crates/emulator-cpu-unicorn/sys/build.rs` applies `crates/emulator-cpu-unicorn/patches/unicorn-msvc.patch` to the submodule once (it needs `git` on `PATH`). The change is behind `_MSC_VER`, so `git status` then shows the submodule as modified; that is expected. If the build says it could not apply the patch, run the `git apply` command it prints.
- **Use the release build.** A debug build is many times slower. Always build and run with `--release`.
- **Missing submodule.** If the build says the Unicorn submodule is not initialized, you cloned without `--recurse-submodules`: run `git submodule update --init --recursive`.

### First-run checklist

The common setup mistakes, in the order people hit them:

1. **Clone with submodules** (above), and on Windows set `CMAKE` before the first `cargo build`.
2. **Use a flash dump, not only the update file.** The update DAT boots to a "turn the power off and on again" error, because it lacks the camera's own data area (see Known limits). Ask the user for a full flash dump of their camera. The camera must be on **5.11 when the dump is made**: a dump of an older version doesn't match the catalog. A user on older firmware updates with Fujifilm's official update first, then makes the dump. Making one needs a read-only dump card on the camera, which this repository doesn't include.
3. **Pass `--overlay xpro2-511-rec`**, or the run stops in the first-start dialogs.
4. **Expect long runs.** About 1.2 M instructions per second on one core, so 1.2 G instructions (the shooting screen) is 10 to 15 minutes, with a silent stretch of about 5 minutes after `100000000 pc ...`. That stretch is not a hang.
5. **Add the power-hold poke** (`--poke-on abb298:1019f64:0c`) for runs past about 0.89 G, or the firmware switches itself off.

## 2. What the user must supply

None of these files are in the repository. Ask the user for their paths. Never copy them into the repository.

| File | What it is | Used by |
| --- | --- | --- |
| Your `ffboot.bin` | The OS image of an X-Pro2 SD start card (the resident RAM image the boot ROM copies to RAM 0). | `--card` |
| Your `ffsys.bin` | The 2 KiB DDR settings header of the same card. | Only the ROM phase (`xpp_rom_start`) and the real camera. |
| Your flash dump **or** official update | Either a full dump of the camera's own NOR flash (`--flash`), or Fujifilm's official update file, e.g. `FWUP0008.DAT` for 5.11 (`--update`). | The flash aperture the firmware reads. |
| Your boot ROM dump | Optional. Only `xpp_rom_start` needs it. | ROM phase |

The supported firmware is **X-Pro2 5.11** (`--configuration xpro2-511`). Other versions are not described in the catalog.

## 3. Running the emulator

### Minimal run, to the shooting screen

```sh
xpp_card_start \
  --configuration xpro2-511 --overlay xpro2-511-rec \
  --card /path/to/your/ffboot.bin \
  --flash /path/to/your/flash-dump.bin \
  --instructions 1200000000 --step 50000000 \
  --out OUT
```

- `--overlay xpro2-511-rec` presets "setup done, English", so the firmware goes straight to the REC screen instead of the first-start dialogs.
- Live view is up from about 0.9 G instructions. `--instructions 1200000000` is enough for a screenshot. A run of 1.2 G takes about 10 to 15 minutes.
- **The run is not hung between 100 M and 150 M.** The display start-up there takes about 5 minutes of host time before the next progress line. Don't stop a run that sits at `100000000 pc ...`.
- With a raw flash dump, the run can switch itself off at about 0.89 G ("power hold released"), because the power-hold handshake is not modelled. Keep it on with
  `--poke-on abb298:1019f64:0c`
  (5.11: when the firmware reaches `0xabb298`, OR `0x0c` into the power-hold flags at `0x1019f64`).

### Every flag of `xpp_card_start`

Instruction counts (`AT`, `N`, `HOLD`) are decimal and count both cores together. Addresses, PCs and values are hexadecimal without `0x`.

**Inputs**

| Flag | Meaning |
| --- | --- |
| `--configuration ID` | Required. The run configuration, `xpro2-511`. |
| `--overlay ID` | Run overlay(s), e.g. `xpro2-511-rec`. |
| `--card FILE` | Your `ffboot.bin` (a card start, the default). |
| `--start flash` | Instead of `--card`: start the loader the ROM copies from flash `0x20000..0x30000`. |
| `--rom-start DIR` | Start from the RAM image and DRAM ranks an `xpp_rom_start` run wrote to `DIR`. |
| `--flash FILE` | Your raw flash dump. Exactly one of `--flash` or `--update`. |
| `--update FILE` | Your official update DAT. The flash image is read from DAT offset `0x25c`, XOR `0xff`. With only the DAT, 5.11 stops at a power-cycle error, because the camera data area is erased. Use `--flash` for working runs (see Known limits). |
| `--card-file CARDPATH=FILE[,..]` | Extra files on the emulated SD card in slot 1, e.g. `DCIM/...=local.jpg`. |
| `--card-in DIR` | Every file under `DIR`, at the same path on the emulated card (e.g. the folder `--card-out` wrote in an earlier run). |
| `--card-out DIR` | At the stop, read the emulated card's FAT32 back and write every file under `DIR`. Also prints `card sectors changed by the run N` and the first changed sectors. The card is formatted fresh each run, so pass `DIR/ffboot.bin` to `--card` and `--card-in DIR` to start a second run from what the first one wrote. |
| `--sub-cpu-header HEX` | The sub-CPU settings header at registers `0x50..`. |

**Length and output**

| Flag | Meaning |
| --- | --- |
| `--instructions N` | Stop after N instructions (default 1 000 000 000). |
| `--step N` | Instructions per progress line (and per input check). |
| `--out DIR` | Required. Where frames and dumps go. |
| `--frames-at N[,..]` | Also save each display output's frame once N instructions ran: `DIR/output<k>-<N>.ppm`. |

**Keys and controls**

| Flag | Meaning |
| --- | --- |
| `--key-at AT:NAME:HOLD[,..]` | Press a named key at instruction AT for HOLD instructions. Names come from `crates/emulator-boot/examples/xpro2-511-keys.json`: `Up`, `Down`, `Left`, `Right`, `MENU/OK`, `Playback`, `Delete`, `DISP/BACK`, `Q`, `AF-L`, `VIEW MODE`, `Fn`, `AE-L` (case-insensitive). ADC keys hold their window's sample, GPIO keys read low. A HOLD of 30 000 000 is a normal press. |
| `--press-at AT:CHANNEL:SAMPLE:HOLD[,..]` | Raw ADC press: hold `SAMPLE` on ADC `CHANNEL`. |
| `--gpio-at AT:BANK:PIN:LEVEL[,..]` | Raw GPIO input level (0 or 1) from instruction AT. |
| `--sub-cpu-at AT:REG:VALUE[,..]` | Set a sub-CPU register at instruction AT. The power switch is register `0x60` bit 0 (set = switched off). |

**Screens: LCD, EVF, OVF**

The firmware picks the display device itself. Output 0 (`output0.ppm`) follows it:

| Screen | How | Output 0 |
| --- | --- | --- |
| Rear LCD | Default | 960x640 |
| EVF | `--gpio-at 900000000:0:15:0,910000000:0:15:1` (a VIEW MODE flick) plus `--set-on 1fef138:1026aef:1,1fc5704:10a832d:0 --break-from 850000000` | 1024x768 finder panel |
| OVF overlay | The same flick plus `--set-on 1fc5704:10a832d:0 --break-from 850000000` | 1024x768 overlay over black |

In 5.11 the display device byte is at `0x1026aef` (0 LCD, 1 EVF, 2 OVF, 3 OVF with the electronic rangefinder). The scene picker at `0x1fef138` reads it. Without an eye sensor the firmware has no reason to switch, so the EVF recipe forces the byte each time the picker runs, and both recipes clear a readiness flag at `0x10a832d`. The firmware's own "VIEWFINDER ONLY" toast after the flick is expected.

**Breakpoints, memory and logs**

| Flag | Meaning |
| --- | --- |
| `--break PC[,..]` | Log each core's arrival at PC (LR, r0-r3, bytes at r0) and continue. |
| `--break-from N` | Arm breakpoints, `--poke-on` and `--set-on` only from instruction N. Armed points slow the run, so arm them late. **Set-on points need it.** |
| `--break-r0 HEX` | Print only the hits whose r0 holds this value. |
| `--break-r0-bytes HEX` | Bytes printed at r0 per hit (default `0x10`). |
| `--break-peek ADDR:LEN[,..]` | Also print these bytes at each hit. |
| `--poke-on PC:ADDR:MASK` | OR MASK into the byte at ADDR whenever a core reaches PC. |
| `--set-on PC:ADDR:VALUE[,..]` | Set the byte at ADDR to VALUE whenever a core reaches PC. |
| `--watch ADDR` / `--watch-bytes N` | Record every access to a physical range. |
| `--watch-arm` | A CPU store into the watched range turns its PC into a breakpoint. |
| `--mmio-watch FROM:ADDR:LEN` | Log bus accesses to a device window from instruction FROM. |
| `--osd-layers 1` | At the stop, save each enabled OSD layer of both display outputs at its own size, as `DIR/osd-<base>-<n>.ppm`. Needs `--mmio-watch 0:fff59000:e000`. Use it when a layer is larger than the output. |
| `--peek ADDR[,..]` | 16 bytes at each address at the stop. |
| `--dump ADDR:LEN` | Physical memory at the stop to `DIR/dump-ADDR.bin`. These are bytes of the user's firmware: keep them out of the repository. |
| `--serial NODE` | A serial port peer's registers at the stop. |
| `--transmit-dump` | The transmit unit's transfers to `DIR/transmit-NNN-chC.bin`. |
| `--force-byte ADDR:VALUE[,..]` | Hold each byte at VALUE: it is rewritten before every slice of `--force-every N` instructions (default 20000), from `--force-from N` on (default 0). A firmware store therefore lasts at most one slice. The summary counts each correction. |
| `--poke-log-every N` | Also print every Nth hit of each `--poke-on`/`--set-on` point. By default only the first hit prints, plus a hit count per point at the end. |
| `--host-profile FROM` | From instruction FROM, profile host time per device and phase into `DIR/host-profile.json`, to see where a slow run spends its time. |

### Speed

- One run uses one host core. Run several independent runs side by side rather than waiting on one; two heavy runs on a small machine slow each other down.
- Typical speed is about 1.2 M instructions/s. With the OVF overlay on, the extra drawing drops it to about 0.5 M/s.
- Breakpoints, `--poke-on`, `--set-on`, `--watch` and `--mmio-watch` cost time on every check: arm them late with `--break-from` and `--mmio-watch FROM:...`.
- Printing on every hit of a busy breakpoint slows a run far more than the check itself. Narrow it with `--break-r0`, or keep set and poke logging at the default.
- Use `--host-profile` when a run is slower than this.

### HUD object log (`osd_objlog.py`)

5.11 draws every HUD item through one routine at `0x1fbafec`. To list what a screen draws, add:

```
--break 1fbafec --break-r0-bytes 48 --break-peek 1026aef:1 --break-from 850000000
```

Save stdout to a log, then:

```sh
python crates/emulator-boot/examples/osd_objlog.py run.log --device 1 --unique
```

Each row lists the display device (`dev`, 0 LCD / 1 EVF / 2 OVF), id, kind, position, size, scale %, alpha %, colour and the raw bytes `+0x3c..+0x47`. `--unique` folds the per-frame repeats and prints a count. EVF objects use a 640x480 canvas: a panel pixel is the object position times 1.6.

### Other examples

- `xpp_rom_start --card DIR ...` runs the real boot ROM (your dump) on an emulated FAT32 card with your `ffsys.bin` and `ffboot.bin`, and checks that RAM equals `ffboot.bin` at hand-over (`--fragment` tests fragmented files). More options:

  | Flag | Meaning |
  | --- | --- |
  | `--nor FLASH` | Boot from the camera's own flash, as a normal power-on does (NOR strap), from an in-memory copy of your flash dump. The dump itself is only read. |
  | `--strap card\|nor` | The boot path the ROM samples. The SD button combo is `card`. Default: `nor` with `--nor`, `card` without. |
  | `--slot empty` | Nothing in the card slot. |
  | `--run N` | Don't stop at the hand-over: run N instructions in all, then report the green LED and write the emulated flash to `OUT/nor-after.bin`. A run that ends at N acts as a power cut at instruction N. |
  | `--handovers N` | Stop at core 0's Nth arrival at RAM 0 (default 1). Use it for a boot path that reaches RAM 0 more than once. |
  | `--trace PC[,..]` | Record core 0's first 4096 arrivals at these addresses, in order, in `rom-start.json`. |
  | `--stop-at PC` | End the run when core 0 reaches PC. |

  In card mode the card holds exactly `ffsys.bin` and `ffboot.bin`; in NOR mode every file in the card directory is placed on the card. The flash chip's SFDP table and the memory controller's training status are modelled from what the ROM accepts, not captured from a camera.
- `xpp_console` serves the LCD and the keys in a browser on `127.0.0.1:8640` (see README).

## 4. Reading the output

stdout, one line per event:

| Line | Meaning |
| --- | --- |
| `<n> pc <core0>,<core1> frames <s0>,<s1>` | Progress every `--step`. When the frame sequence numbers keep rising, the firmware is drawing. When the PCs stay the same across lines, the run is stuck in a poll. |
| `bars output0.ppm 960x640 left L right R top T bottom B` | For each saved frame: how many fully black border columns and rows (every channel ≤ 16) it has. Use it to spot black side bars or letterboxing. |
| `press`, `gpio`, `sub-cpu`, `poke` lines | The input you scheduled, with the instruction count at which it took effect. |
| `breakpoints armed at <n>` | `--break-from` reached. |
| `mmio <addr> <op> pc ... last value ...` | `--mmio-watch` summary per register. |
| `osd <base> layer <n> WxH buffer ... -> file` | `--osd-layers` output. |
| `flash erases E programs P ...` | The firmware's writes to the emulated flash. The dump file itself is never written. |
| `stopped after N instructions: <error>` | The run hit something unmodelled, e.g. an access to an undeclared device. The error names the address. |
| `ran N instructions` | A normal end. |

Files in `--out`: `output0.ppm` (main panel: LCD, EVF or OVF) and `output1.ppm` (second display output), plus whatever `--frames-at`, `--osd-layers` and `--dump` asked for. To view a PPM, convert it, for example with Python Pillow: `Image.open('output0.ppm').save('output0.png')`.

## 5. Known limits

- **No shutter or capture.** Pressing the shutter does not take a picture. There is no sensor or capture pipeline, and nothing is written to the card as a JPEG or RAF.
- **No scene.** Live view is a single flat colour. AE and the HUD run; the picture does not.
- **Assumed ready bits.** The display unit at `0xfff67000` reads `+0x00` bit 0 as always set (`idle_bits`), and `+0x10` bit 24 follows the request bit 28 of the same word (`echo_bits` in `catalog/soc/xpp/soc.json`): set while the firmware holds the request, clear after it lets go. The EVF switch polls them. This behavior is inferred from the firmware's waits, not measured on a camera. The two imaging blocks at `0xfffe0000` and `0xfff70000` are modelled the same way, only as far as the firmware's start and stop handshakes need.
- **The update file alone stops at a power-cycle error. A flash dump is required.** With `--update FWUP0008.DAT` instead of a flash dump, 5.11 reaches the shooting screen and then stops at its "turn the power off and on again" error, in Japanese, ignoring keys. The DAT only covers flash up to `0x3310000`. The camera's own data area (settings, calibration, language) is not in it, so the emulated flash has that area erased, and the firmware's start-up check fails. This is missing data, not an emulator fault; a camera with an erased data area would very likely stop the same way. For a working shooting screen, pass a flash dump of your own camera with `--flash`.
- **Power hold** is not modelled. Use the `--poke-on` above for runs longer than about 0.89 G with a flash dump.
- **No eye sensor and no lens.** The EVF and OVF need the recipes above. Dials are not modelled; use keys.
- Only firmware 5.11 is described. Runs are slow (minutes per G instructions) and deterministic: the same flags give the same frames.

## 6. Building a bootable SD card from your own firmware files

The X-Pro2's boot ROM can start an OS image from the SD card in slot 1 instead of from flash. Making a card does not change the camera. **Writing the camera's flash is a different, risky act. Nothing in this guide does it, and an agent must never do it.**

### Card layout

- One SD card, 8 to 32 GB, formatted **FAT32** (MBR, one partition). On Windows: Format, FAT32, 32 KB allocation units.
- In the card's root directory, exactly these two files (lower case, no folders):

  | Name | Content |
  | --- | --- |
  | `ffsys.bin` | Your DDR settings header, 2048 bytes |
  | `ffboot.bin` | Your OS image (about 40 MB for 5.11) |

- Other files on the card are ignored by the ROM. Keep the card otherwise empty.

### Checks before the card goes into a camera

Run all of these. Stop at the first failure.

1. **Sizes and names.** `ffsys.bin` is 2048 bytes, and both names are exact and in the root.
2. **Hashes.** Record SHA-256 of both files. After copying, read them back from the card and compare, to catch a bad copy or a bad card.
3. **ROM phase in the emulator** (if the user has a boot ROM dump): `xpp_rom_start` on a directory with the two files must report that RAM equals `ffboot.bin`.
4. **Start in the emulator.** Run `xpp_card_start` with this `ffboot.bin` and the user's own flash dump or update. It must:
   - reach the shooting screen (`output0.ppm` shows the REC HUD, and the frame numbers keep rising);
   - end with `ran N instructions`, not `stopped after ...`;
   - report `flash erases 0 programs 0`. A card that is only meant to start the camera must not write flash. Any erase or program is a reason to stop.
5. **Eject safely** (Windows "Eject" or `sync`) before pulling the card.

### Starting the camera from the card

1. No USB cable. Card in slot 1, slot 2 empty.
2. Battery out, wait 10 seconds, battery in. This forces a cold start.
3. Hold the **rear command dial pressed in** and the **Fn button**, then switch on. Keep holding for about 5 seconds.
4. To stop at any time, take the battery out. Taking the card out and starting normally returns to the firmware in flash.

### The read-only flash backup rule

- Before any experiment, the user makes a **full flash dump** of their own camera, with a tool that only reads. Keep at least two copies off the card, with their SHA-256 written down, and set the files read-only.
- The emulator only reads a dump: `--flash` copies it into memory, and the firmware's writes go to the emulated copy.
- Never pass the backup to anything that writes, never write it back to a camera from an agent, and never commit it or any part of it. A dump holds the camera's serial number, calibration and settings.
- An agent never writes to the camera's flash and never writes to the user's card or drive without being asked for that exact write.

## 7. Code rules (from upstream FujiMod)

Use TypeScript for all maintained browser, worker, Node, build and test source
(`.ts`, `.mts`, `.cts`, `.tsx`). Do not add JavaScript source files or executable
inline HTML scripts. Generate browser/wasm-bindgen JavaScript only in ignored
build directories. Keep types in the implementation rather than handwritten
`.d.ts` facades for untyped code.

Every TypeScript configuration must explicitly disable `allowJs`, including
inherited effective settings. Never pass `--allowJs` to tooling. Check source,
scripts and tests without `@ts-nocheck`, `@ts-ignore`, blanket `any` or weakened
compiler checks. Run `npm run check:typescript-policy` and the affected type
checks and tests before committing. The policy check runs in CI.

Checked-in generated files carry `.generated` before their extension
(`control-ids.generated.json`). Never edit them by hand: change their inputs or
generator and regenerate. Their checks fail when the checked-in copy differs
from a fresh generation. Never mix generated and hand-authored content in one
file: a generator writes whole files, and hand-authored facts live in separate
files that generators only read.

Never put binary data larger than 128 bytes in JSON, whether as base64, hex or
number arrays. Write it to a separate binary file and reference that file by path from the JSON.

## 8. Commits in this repository

- XP2EMU has a single branch, `main`. Do not create branches, worktrees or clones for work in it.
- Commit locally with plain `git add PATHS` and `git commit`. Name the paths; never `git add -A` in a checkout that holds firmware files.
- **Never push.** The owner approves every push. The upstream `mise run commit` and `mise run land` helpers push on their own, so do not use them here.
- Before a commit, check that nothing staged is firmware, a dump, a serial number or a `*.bin`/`*.DAT` file: `git diff --cached --stat`.
- GitHub Actions workflows run only on `workflow_dispatch`, started by a person. Do not add `push`, `pull_request`, `schedule` or other automatic triggers.
