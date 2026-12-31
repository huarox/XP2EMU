//! The boot ROM phase of an X-Processor Pro card (F+D) cold start.
//!
//! Runs the real boot ROM (`--rom`, the 0x10000-byte dump from 0xfff00000) on
//! the XP4 board's X-Processor Pro boot wiring with the exact card files
//! (`--card DIR` holding `ffsys.bin` and `ffboot.bin`) until core 0 reaches
//! RAM 0, where the ROM hands over to `ffboot.bin`. It then writes, to
//! `--out`:
//!
//! - `ram.bin`: RAM from 0 for the length of `ffboot.bin`, as the ROM left it;
//! - `rom-start.json`: the instructions run, whether the loaded RAM equals
//!   `ffboot.bin`, and every device state the board keeps (the DDR controller
//!   words the ROM programmed from `ffsys.bin` among them).
//!
//! The wiring is the one the ROM-to-SD test of the Python bindings uses (GFX
//! 50R Agate record): ROM 0x8000 bytes read-only at 0xfff00000 and aliased at
//! 0 until the ROM selects the remap, its SRAM page at 0xfff0d000, the reset
//! gates, clock and DDR controller of the boot controller, and the SD host at
//! 0xfff92000 with a FAT card that holds only the two files.
use fujimod_emulator_xp4_board::{Definition, Session};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;

const RAM: u64 = 0x4000_0000;

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut options = BTreeMap::new();
    while let Some(key) = args.next() {
        let value = args.next().ok_or(format!("{key} needs a value"))?;
        options.insert(key, value);
    }
    let take = |key: &str| options.get(key).cloned();
    let rom = std::fs::read(take("--rom").ok_or("--rom is required")?).map_err(|e| e.to_string())?;
    let card = PathBuf::from(take("--card").ok_or("--card is required")?);
    let out = PathBuf::from(take("--out").ok_or("--out is required")?);
    let limit: u64 = take("--instructions")
        .unwrap_or_else(|| "200000000".into())
        .parse()
        .map_err(|_| "--instructions is not a number")?;
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    // --nor FLASH: boot in NOR strap mode (selector 0x18) from an in-memory
    // copy of FLASH behind the flash controller; FLASH itself is only read.
    let nor: Option<Vec<u8>> = take("--nor")
        .map(|path| std::fs::read(&path).map_err(|e| format!("{path}: {e}")))
        .transpose()?;
    // --strap card|nor: the boot strap the ROM samples (the SD combo is
    // card). Default: nor with --nor, card without.
    let card_strap = match take("--strap").as_deref() {
        None => nor.is_none(),
        Some("card") => true,
        Some("nor") if nor.is_some() => false,
        _ => return Err("--strap takes card or nor (nor needs --nor)".into()),
    };
    // --slot empty: nothing in the card slot (present-state bit 16 clear).
    let empty_slot = match take("--slot").as_deref() {
        None | Some("card") => false,
        Some("empty") => true,
        _ => return Err("--slot takes card or empty".into()),
    };
    // --run N: do not stop at the hand-over; run N instructions in all, then
    // report the green LED (GPIO 0xfff0c000 port 10 bit 12, sampled every 1M
    // instructions) and write the NOR medium to OUT/nor-after.bin. A run that
    // ends at N is a power cut at N.
    let run_to: Option<u64> = take("--run")
        .map(|n| n.parse())
        .transpose()
        .map_err(|_| "--run is decimal")?;
    // --handovers N: stop at core 0's Nth arrival at RAM 0 (default 1). A
    // boot path can reach RAM 0 more than once.
    let handovers: u32 = take("--handovers")
        .unwrap_or_else(|| "1".into())
        .parse()
        .map_err(|_| "--handovers is decimal")?;
    // Card mode: exactly ffsys.bin and ffboot.bin. NOR mode: every file in
    // the card directory.
    let names: Vec<String> = if nor.is_some() {
        let mut names: Vec<String> = std::fs::read_dir(&card)
            .map_err(|e| e.to_string())?
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_type().is_ok_and(|t| t.is_file()))
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    } else {
        vec!["ffsys.bin".into(), "ffboot.bin".into()]
    };
    let files: Vec<(String, Vec<u8>)> = names
        .iter()
        .map(|name| {
            std::fs::read(card.join(name))
                .map(|bytes| (name.to_string(), bytes))
                .map_err(|e| format!("{name}: {e}"))
        })
        .collect::<Result<_, _>>()?;
    let ffboot = files
        .iter()
        .find(|(name, _)| name == "ffboot.bin")
        .map(|(_, bytes)| bytes.clone())
        .unwrap_or_default();
    // --fragment EXTENTS:GAP[:reversed]: store ffboot.bin in EXTENTS runs with
    // GAP free 32 KiB clusters between them (reversed: later runs first).
    let fragment = match take("--fragment") {
        None => serde_json::Value::Null,
        Some(text) => {
            let parts: Vec<&str> = text.split(':').collect();
            let number = |i: usize| -> Result<u32, String> {
                parts.get(i).ok_or("--fragment takes EXTENTS:GAP[:reversed]")?.parse().map_err(|_| "--fragment numbers are decimal".to_string())
            };
            json!({"path": "ffboot.bin", "extents": number(0)?, "gap_clusters": number(1)?,
                   "reversed": parts.get(2) == Some(&"reversed")})
        }
    };
    let mut definition = json!({
        "ram_size": RAM,
        "cores": 2,
        "discovery": true,
        "labels": [0],
        "memory_regions": [
            {"base": 0xfff0_0000u64, "size": 0x8000, "permissions": 5},
            {"base": 0xfff0_d000u64, "size": 0x1000, "permissions": 7},
        ],
        "initial_registers": [[[{"Arm32": {"R": 15}}, 0xfff0_0000u64]], [[{"Arm32": {"R": 15}}, 0xfff0_0000u64]]],
        "dram_alias": 0x4000_0000u64,
        "pmu_cycles_per_tick": 64,
        "xpp_reset_gates": 0xfff0_a000u64,
        "xpp_power": 0xfff1_0000u64,
        "xpp_dram": [0xfff0_e000u64, 0],
        "xpp_boot": {
            "card_strap": card_strap,
            "low_alias": 0xfff0_0000u64,
            "options": {
                "selector_base": 0xfff0_a000u64,
                "clock_base": 0xfff1_0000u64,
                "ddr_base": 0xfff0_e000u64,
                "remap_base": 0xff00_0000u64,
                "bus_bases": (0xff24_2000u64..0xff24_9000).step_by(0x1000).collect::<Vec<_>>(),
                "memory_port_bases": [0xff14_2000u64, 0xff14_3000u64, 0xff14_7000u64, 0xff14_8000u64],
                "decoder": 0,
                "normal_selector": 0x18,
                "card_selector": 0,
                "settle_ticks": 2,
                "refresh_level": 0,
            },
        },
        "xpp_sd": {
            "empty": empty_slot,
            "options": {
                "base": 0xfff9_2000u64, "register_offset": 0x200, "transfer_ticks": 16,
                "clock_ticks": 2, "reset_ticks": 2, "rca": 1, "ram_bytes": RAM,
            },
            "card": {
                "sectors": 0x80_0000, "max_dirty_sectors": 524288, "partition_start": 2048,
                "sectors_per_cluster": 64, "label": "RECOVERY", "read_only_files": [],
                "fragment": fragment,
            },
        },
    });
    if nor.is_some() {
        // Micron MT25Q 512 Mbit as the boot ROM's NOR probe reads it: SFDP
        // header, one parameter header pointing at the basic table at 0x30,
        // whose DWORD3 names the 1-4-4 fast read 0xeb (1 mode, 9 dummy
        // clocks). Model inputs, not captured from the camera.
        let mut sfdp = vec![0xffu8; 0x3c];
        for (at, word) in [
            (0x00, 0x5044_4653u32), (0x04, 0xff00_0106), (0x08, 0x1001_0600), (0x0c, 0xff00_0030),
            (0x30, 0xfff3_20e5), (0x34, 0x1fff_ffff), (0x38, 0x6b08_eb29),
        ] {
            sfdp[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
        definition["xpp_storage"] = json!({
            "flash_controller": 0xfff1_4000u64, "aperture": 0xf000_0000u64, "aperture_size": 0x800_0000u64,
            "dma": 0xfff1_8000u64, "dma_irq_routes": [207, 208, 209, 210, 211, 212, 213, 214], "dma_setup_ticks": 1, "dma_bytes_per_tick": 4,
            // Only the NOR strap executes from the aperture; under the card
            // strap it stays the live, writable controller window.
            "execute_after_remap": !card_strap,
            "nor": {
                "chip_select": 0,
                "registers": {"enhanced_volatile_reset": 0xff, "write_ticks": 1,
                              "identification": [0x20, 0xba, 0x20], "sfdp": sfdp},
                "array": {"page_bytes": 256, "erase_ticks": 1000, "page_ticks": 100},
            },
        });
    }
    if run_to.is_some() || nor.is_some() {
        definition["gpio"] = json!(vec![0u16; 16]);
        definition["gpio_base"] = json!(0xfff0_c000u64);
    }
    let definition: Definition =
        serde_json::from_value(definition).map_err(|e| format!("definition: {e}"))?;
    let session = Session::new(definition, nor.clone(), files)?;
    session.write(0xfff0_0000usize, rom.get(..0x8000).ok_or("the ROM dump is shorter than 0x8000")?)?;
    // Stop the board when core 0 first fetches RAM 0 after the remap: the
    // observer's error ends the run there, before ffboot.bin executes.
    const HANDOVER: &str = "hand-over to RAM 0";
    // --trace PC[,..] (hex): record core 0's arrivals at these addresses, in
    // order (the first 4096), in rom-start.json.
    let traced: Vec<u64> = take("--trace")
        .map(|list| list.split(',').map(|a| u64::from_str_radix(a.trim_start_matches("0x"), 16)).collect())
        .transpose()
        .map_err(|_| "--trace addresses are hexadecimal")?
        .unwrap_or_default();
    // --stop-at PC (hex): end the run when core 0 reaches PC, like a hand-over.
    let stop_at: Option<u64> = take("--stop-at")
        .map(|a| u64::from_str_radix(a.trim_start_matches("0x"), 16))
        .transpose()
        .map_err(|_| "--stop-at is hexadecimal")?;
    let trace = std::rc::Rc::new(std::cell::RefCell::new(Vec::<u64>::new()));
    let tracing = (trace.clone(), traced.clone());
    let arrivals = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let counted = arrivals.clone();
    session.set_instruction_observer(Some(std::rc::Rc::new(move |core, address| {
        if core == 0 && tracing.1.contains(&address) && tracing.0.borrow().len() < 4096 {
            tracing.0.borrow_mut().push(address);
        }
        if core == 0 && Some(address) == stop_at {
            return Err(HANDOVER.to_string());
        }
        if core == 0 && address == 0 {
            counted.set(counted.get() + 1);
            if run_to.is_none() && counted.get() >= handovers {
                return Err(HANDOVER.to_string());
            }
        }
        Ok(())
    })));
    session.instruction_points(0, [vec![0], traced, stop_at.into_iter().collect()].concat())?;
    if let Some(run_to) = run_to {
        let led = |session: &Session| -> Option<bool> {
            session.state(false).gpio.map(|ports| ports[10][0] & (1 << 12) != 0)
        };
        let mut changes: Vec<(u64, bool)> = vec![];
        let mut failure = None;
        let mut quiescent = false;
        let mut ram_at_handover: Option<bool> = None;
        while session.state(false).instructions < run_to {
            let before = session.state(false).instructions;
            let left = run_to - before;
            let result = session.run_board(left.min(1_000_000), 1000);
            let state = session.state(false);
            if ram_at_handover.is_none() && arrivals.get() > 0 {
                let mut ram = vec![0; ffboot.len()];
                session.read(0, &mut ram)?;
                ram_at_handover = Some(!ffboot.is_empty() && ram == ffboot);
            }
            let level = led(&session);
            if let Some(level) = level
                && changes.last().is_none_or(|&(_, last)| last != level)
            {
                changes.push((state.instructions, level));
            }
            if let Some(f) = state.failure.clone().or(result.err()) {
                failure = Some(f);
                break;
            }
            // Every core sleeps and nothing will wake one: the run is over.
            if state.instructions == before {
                quiescent = true;
                break;
            }
        }
        // The lamp is active-low: "on" in the led_* fields is the pin level, so
        // true means dark. Blink counts are the same either way.
        // Blink pattern: OFF stretches between ON stretches; a group ends at
        // an ON stretch at least twice as long as the shortest one.
        let mut ons = vec![];
        for w in changes.windows(2) {
            if w[0].1 {
                ons.push(w[1].0 - w[0].0);
            }
        }
        let short = ons.iter().copied().min().unwrap_or(0);
        let mut groups = vec![];
        let mut count = 0;
        for &on in &ons {
            if on >= 2 * short && short > 0 {
                if count > 0 {
                    groups.push(count);
                }
                count = 0;
            }
            count += 1;
        }
        let devices = session.device_state_json();
        let mut written = vec![];
        if let Some(flash) = &nor {
            let mut medium = flash.clone();
            for text in devices.values() {
                let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else { continue };
                if let Some(overlay) = value["aperture_contents"]["overlay"].as_object() {
                    for (index, bytes) in overlay {
                        let at = index.parse::<usize>().map_err(|e| e.to_string())? * 0x1000;
                        let bytes: Vec<u8> = serde_json::from_value(bytes.clone()).map_err(|e| e.to_string())?;
                        medium[at..at + bytes.len()].copy_from_slice(&bytes);
                        written.push(format!("{at:#x}"));
                    }
                }
            }
            std::fs::write(out.join("nor-after.bin"), &medium).map_err(|e| e.to_string())?;
        }
        let flash_state = devices
            .iter()
            .find(|(_, text)| text.contains("aperture_contents"))
            .and_then(|(_, text)| serde_json::from_str::<serde_json::Value>(text).ok())
            .map(|mut v| {
                v["aperture_contents"] = json!("omitted");
                v
            });
        let state = session.state(false);
        let report = json!({
            "instructions": state.instructions,
            "strap": if card_strap { "card" } else { "nor" },
            "arrivals_at_ram_0": arrivals.get(),
            "ram_equals_ffboot_at_handover": ram_at_handover,
            "failure": failure,
            "all_cores_asleep": quiescent,
            "led_port_registers": session.state(false).gpio.map(|ports| ports[10].to_vec()),
            "led_changes": changes,
            "led_on_at_end": led(&session),
            "led_on_lengths": ons,
            "led_blink_groups": groups,
            "nor_granules_differing_from_input": written,
            "flash_state": flash_state,
            "trace": trace.borrow().iter().map(|a| format!("{a:#x}")).collect::<Vec<_>>(),
        });
        std::fs::write(out.join("run.json"), serde_json::to_string_pretty(&report).unwrap())
            .map_err(|e| e.to_string())?;
        std::fs::write(out.join("final-state.json"), serde_json::to_string_pretty(&session.state(true)).unwrap())
            .map_err(|e| e.to_string())?;
        println!(
            "ran {} instructions ({}); arrivals at RAM 0 {}; LED groups {:?}; NOR granules changed {}",
            state.instructions,
            report["failure"].as_str().unwrap_or("no failure"),
            arrivals.get(),
            report["led_blink_groups"],
            report["nor_granules_differing_from_input"].as_array().map_or(0, |a| a.len()),
        );
        return Ok(());
    }
    let mut instructions = None;
    while session.state(false).instructions < limit {
        let result = session.run_board(1_000_000, 1000);
        let state = session.state(false);
        let failure = state.failure.clone().or(result.err());
        match failure {
            Some(failure) if failure.contains(HANDOVER) => {
                instructions = Some(state.instructions);
                break;
            }
            Some(failure) => return Err(format!("ROM phase stopped: {failure}")),
            None => {}
        }
    }
    let Some(instructions) = instructions else {
        // Where the cores are instead: recent branches, waits and aborts.
        let state = session.state(true);
        std::fs::write(out.join("stalled.json"), serde_json::to_string_pretty(&state).unwrap())
            .map_err(|e| e.to_string())?;
        return Err(format!(
            "core 0 did not reach RAM 0 within {limit} instructions (arrivals {}); state in stalled.json",
            arrivals.get()
        ));
    };
    let mut ram = vec![0; ffboot.len().max(0x10000)];
    session.read(0, &mut ram)?;
    std::fs::write(out.join("ram.bin"), &ram).map_err(|e| e.to_string())?;
    // --dump ADDR:LEN[,..] (hex): also write OUT/dump-ADDR.bin.
    for item in take("--dump").unwrap_or_default().split(',').filter(|i| !i.is_empty()) {
        let (a, n) = item.split_once(':').ok_or("--dump takes ADDR:LEN in hex")?;
        let a = usize::from_str_radix(a, 16).map_err(|_| "--dump address is hexadecimal")?;
        let n = usize::from_str_radix(n, 16).map_err(|_| "--dump length is hexadecimal")?;
        let mut bytes = vec![0; n];
        session.read(a, &mut bytes)?;
        std::fs::write(out.join(format!("dump-{a:x}.bin")), &bytes).map_err(|e| e.to_string())?;
    }
    let devices: BTreeMap<String, serde_json::Value> = session
        .device_state_json()
        .into_iter()
        .map(|(name, text)| (name, serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text))))
        .collect();
    let report = json!({
        "instructions": instructions,
        "ram_equals_ffboot": !ffboot.is_empty() && ram[..ffboot.len()] == ffboot[..],
        "arrivals_at_ram_0": arrivals.get(),
        "trace": trace.borrow().iter().map(|a| format!("{a:#x}")).collect::<Vec<_>>(),
        // NOR mode: which flash block RAM 0..0x10000 holds (stage one
        // copies 64 KiB from its literal source).
        "ram_flash_block": nor.as_ref().and_then(|flash| {
            (0..0x80).map(|n| n * 0x10000).find(|&at: &usize| {
                flash.get(at..at + 0x10000).is_some_and(|block| block == &ram[..0x10000])
            })
        }),
        "ffboot_bytes": ffboot.len(),
        "devices": devices,
    });
    std::fs::write(out.join("rom-start.json"), serde_json::to_string_pretty(&report).unwrap())
        .map_err(|e| e.to_string())?;
    println!(
        "ROM handed over to RAM 0 after {instructions} instructions (arrival {}); RAM equals ffboot.bin: {}; RAM 0..0x10000 is flash block {}",
        arrivals.get(),
        report["ram_equals_ffboot"],
        report["ram_flash_block"],
    );
    Ok(())
}
