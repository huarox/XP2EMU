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
    let files: Vec<(String, Vec<u8>)> = ["ffsys.bin", "ffboot.bin"]
        .iter()
        .map(|name| {
            std::fs::read(card.join(name))
                .map(|bytes| (name.to_string(), bytes))
                .map_err(|e| format!("{name}: {e}"))
        })
        .collect::<Result<_, _>>()?;
    let ffboot = files[1].1.clone();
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
    let definition = json!({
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
            "card_strap": true,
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
    let definition: Definition =
        serde_json::from_value(definition).map_err(|e| format!("definition: {e}"))?;
    let session = Session::new(definition, None, files)?;
    session.write(0xfff0_0000usize, rom.get(..0x8000).ok_or("the ROM dump is shorter than 0x8000")?)?;
    // Stop the board when core 0 first fetches RAM 0 after the remap: the
    // observer's error ends the run there, before ffboot.bin executes.
    const HANDOVER: &str = "hand-over to RAM 0";
    session.set_instruction_observer(Some(std::rc::Rc::new(|core, address| {
        if core == 0 && address == 0 { Err(HANDOVER.to_string()) } else { Ok(()) }
    })));
    session.instruction_points(0, vec![0])?;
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
    let instructions = instructions.ok_or(format!("core 0 did not reach RAM 0 within {limit} instructions"))?;
    let mut ram = vec![0; ffboot.len()];
    session.read(0, &mut ram)?;
    std::fs::write(out.join("ram.bin"), &ram).map_err(|e| e.to_string())?;
    let devices: BTreeMap<String, serde_json::Value> = session
        .device_state_json()
        .into_iter()
        .map(|(name, text)| (name, serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text))))
        .collect();
    let report = json!({
        "instructions": instructions,
        "ram_equals_ffboot": ram == ffboot,
        "ffboot_bytes": ffboot.len(),
        "devices": devices,
    });
    std::fs::write(out.join("rom-start.json"), serde_json::to_string_pretty(&report).unwrap())
        .map_err(|e| e.to_string())?;
    println!(
        "ROM handed over to RAM 0 after {instructions} instructions; RAM equals ffboot.bin: {}",
        ram == ffboot
    );
    Ok(())
}
