//! Start an X-Processor Pro card image on the strict XPP graph board.
//!
//! The board starts as the boot ROM leaves it after a card (F+D) start: the
//! whole `ffboot.bin` at RAM 0, core 0 at 0 and core 1 waiting for the
//! stage-2 wake SGI in a small stub at the top of the first DRAM bank (the
//! ROM's own wait and its `ffsys.bin` DDR set-up are not executed). The flash
//! aperture reads the caller's image: the registered update from flash
//! offset 0 (`--update`, the DAT from `0x25c`, XOR `0xff`) or a raw flash
//! image (`--flash`). Any access to an undeclared device stops the run.
//!
//! ```text
//! cargo run --release -p fujimod-emulator-boot --example xpp_card_start -- \
//!     --configuration xpro2-511 --card ffboot.bin --update FWUP0008.DAT \
//!     --instructions 2000000000 --out DIR
//! ```
//!
//! Writes `DIR/output<N>.ppm` for the last frame of each display output and
//! prints a progress line per step: instructions, both cores' PC and the
//! frame sequence of each output, and a `bars` line per saved frame (black
//! border columns and rows). `--key-at AT:NAME:HOLD` presses a named key
//! (Q, MENU/OK, ...) from `xpro2-511-keys.json`.
use fujimod_catalog_resolution::ResolvedConfiguration;
use fujimod_emulator::board::bus::Mode;
use fujimod_emulator_boot::graph::ProcessorStart;
use fujimod_emulator_boot::xpp::{Inputs, assemble};
use fujimod_emulator_cpu::{ExecutionPolicy, Register};
use fujimod_emulator_xpp::board::{Spec, build};
use std::collections::BTreeMap;

#[path = "xpp_common/mod.rs"]
mod xpp_common;
use std::path::PathBuf;

/// Where core 1 waits: the top page of the first DRAM bank, above every card image.
const CARD_WAIT: u64 = 0x3fff_f000;
/// XOR key and DAT offset of flash offset 0 in an X-Processor Pro update.
const UPDATE_BIAS: usize = 0x25c;
/// Flash range of the loader that a flash start copies to RAM 0.
const LOADER: std::ops::Range<usize> = 0x20000..0x30000;

/// Core 1's wait: enable its GIC CPU interface (PMR 0xff, CTLR 1), WFI until
/// the wake SGI is pending, then run from RAM 0 with the SGI still pending.
fn card_wait(cpu_interface: u64) -> Vec<u8> {
    let wide = |opcode: u32, value: u32| opcode | (value & 0xf000) << 4 | (value & 0xfff);
    let base = cpu_interface as u32;
    [
        wide(0xe300_0000, base & 0xffff),
        wide(0xe340_0000, base >> 16),
        0xe3a0_10ff,
        0xe580_1004,
        0xe3a0_1001,
        0xe580_1000,
        0xe320_f003,
        0xe3a0_f000,
    ]
    .iter()
    .flat_map(|word| word.to_le_bytes())
    .collect()
}

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut options = BTreeMap::new();
    while let Some(key) = args.next() {
        let value = args.next().ok_or(format!("{key} needs a value"))?;
        options.insert(key, value);
    }
    let take = |key: &str| options.get(key).cloned();
    let configuration = take("--configuration").ok_or("--configuration is required")?;
    let flash = match (take("--update"), take("--flash")) {
        (Some(update), None) => {
            let data = std::fs::read(update).map_err(|e| format!("update: {e}"))?;
            data.get(UPDATE_BIAS..)
                .ok_or("update is shorter than its header")?
                .iter()
                .map(|byte| byte ^ 0xff)
                .collect::<Vec<u8>>()
        }
        (None, Some(path)) => std::fs::read(path).map_err(|e| format!("flash image: {e}"))?,
        _ => return Err("give exactly one of --update and --flash".into()),
    };
    // A card start runs the card's ffboot.bin; a flash start runs the loader the
    // boot ROM's flash pre-boot copies from flash 0x20000..0x30000 to RAM 0.
    // --rom-start DIR: the RAM image and DRAM ranks of an xpp_rom_start run.
    let rom = take("--rom-start").map(|dir| xpp_common::rom_start(std::path::Path::new(&dir))).transpose()?;
    let card = match (take("--start").as_deref(), take("--card")) {
        _ if rom.is_some() => rom.as_ref().unwrap().image.clone(),
        (Some("flash"), None) => flash
            .get(LOADER.clone())
            .ok_or("flash image is shorter than its loader")?
            .to_vec(),
        (None | Some("card"), Some(path)) => {
            std::fs::read(path).map_err(|e| format!("card image: {e}"))?
        }
        _ => return Err("give --card IMAGE, or --start flash without --card".into()),
    };
    let limit: u64 = take("--instructions")
        .unwrap_or_else(|| "1000000000".into())
        .parse()
        .map_err(|_| "--instructions is not a number")?;
    let step: u64 = take("--step")
        .unwrap_or_else(|| "10000000".into())
        .parse()
        .map_err(|_| "--step is not a number")?;
    let out = PathBuf::from(take("--out").ok_or("--out is required")?);
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let overlays: Vec<String> = take("--overlay").into_iter().collect();

    let resolved = ResolvedConfiguration::with_overlays(&configuration, &overlays)?;
    let starts: Vec<ProcessorStart> = resolved
        .reference
        .soc
        .processors
        .iter()
        .enumerate()
        .map(|(core, processor)| ProcessorStart {
            processor_id: processor.id.clone(),
            released: true,
            registers: vec![
                (Register::Pc, if core == 0 { 0 } else { CARD_WAIT }),
                (Register::Pstate, 0xd3),
            ],
        })
        .collect();
    // --sub-cpu-header HEX: the sub-CPU settings header at registers 0x50.., as
    // a user profile places it.
    let header: Vec<(u8, u8)> = match take("--sub-cpu-header") {
        Some(hex) => (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).map(|b| (0x50 + i as u8, b)))
            .collect::<Result<_, _>>()
            .map_err(|_| "--sub-cpu-header is hexadecimal")?,
        None => vec![],
    };
    // Configuration assets the hardware inputs name (statistics window buffers).
    let assets = xpp_common::configuration_assets(&resolved)?;
    let assembly = assemble(
        &resolved,
        &Inputs {
            starts: &starts,
            sub_cpu_registers: &header,
            assets: &assets,
            sensor_image: None,
        },
    )?;
    let mut assembly = assembly;
    if let Some(rom) = &rom {
        xpp_common::apply_ranks(&mut assembly.execution, rom.ranks, 0x4000_0000)?;
        println!("ROM start: {} rank(s), ROM phase {} instructions", rom.ranks, rom.instructions);
    }
    let cpu_interface = assembly.devices["gic"]["cpu_interface"]
        .as_u64()
        .ok_or("GIC CPU interface missing")?;
    let distributor = assembly.devices["gic"]["distributor"]
        .as_u64()
        .ok_or("GIC distributor missing")?;
    // --card-file CARDPATH=FILE[,..]: files on the SD card in slot 1 at power-on.
    let mut devices = assembly.devices;
    let mut backing = BTreeMap::from([(assembly.flash_asset.to_string(), flash)]);
    let mut card_files: Vec<(String, PathBuf)> = Vec::new();
    // --card-in DIR: every file under DIR, at the same path on the card (for
    // example a folder written by --card-out of an earlier run).
    if let Some(dir) = take("--card-in") {
        fn walk(root: &std::path::Path, dir: &std::path::Path, files: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
            let mut entries: Vec<_> = std::fs::read_dir(dir)
                .map_err(|e| format!("--card-in {}: {e}", dir.display()))?
                .collect::<Result<_, _>>()
                .map_err(|e| e.to_string())?;
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let path = entry.path();
                if path.is_dir() {
                    walk(root, &path, files)?;
                } else {
                    let relative = path.strip_prefix(root).map_err(|e| e.to_string())?;
                    let card_path = relative.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
                    files.push((card_path, path));
                }
            }
            Ok(())
        }
        let root = PathBuf::from(dir);
        walk(&root, &root, &mut card_files)?;
    }
    if let Some(list) = take("--card-file") {
        for item in list.split(',') {
            let (card_path, local) = item.split_once('=').ok_or("--card-file takes CARDPATH=FILE")?;
            card_files.push((card_path.to_owned(), PathBuf::from(local)));
        }
    }
    if !card_files.is_empty() {
        let sd = devices["nodes"]
            .as_array_mut()
            .and_then(|nodes| nodes.iter_mut().find(|node| node["name"] == "sd"))
            .ok_or("the board has no SD node")?;
        for (index, (card_path, local)) in card_files.iter().enumerate() {
            let bytes = std::fs::read(local).map_err(|e| format!("card file {}: {e}", local.display()))?;
            println!("card in {card_path} {} bytes", bytes.len());
            let asset = format!("card-file-{index}");
            sd["model"]["files"][card_path.as_str()] = serde_json::Value::String(asset.clone());
            backing.insert(asset, bytes);
        }
    }
    let card_out = take("--card-out").map(PathBuf::from);
    let spec: Spec = serde_json::from_value(devices).map_err(|e| e.to_string())?;
    let mut built = build(assembly.execution, spec, &backing, Mode::Strict)?;
    let nodes = built.nodes.clone();
    let board = &mut built.board;
    if card.len() as u64 > CARD_WAIT {
        return Err("the card image overlaps the core 1 wait".into());
    }
    board.write_physical(0, &card)?;
    board.write_physical(CARD_WAIT, &card_wait(cpu_interface))?;
    // The card as formatted, to report which sectors the run changed.
    let card_at_start = match (&card_out, nodes.get("sd")) {
        (Some(_), Some(&id)) => board.with_device::<fujimod_emulator_xpp::sd::Controller, _>(id, |sd| {
            use fujimod_emulator_devices::Device;
            sd.card_slot().map(|slot| slot.card().clone())
        })?,
        _ => None,
    };
    board.set_execution_policy(ExecutionPolicy::Exact)?;
    if let Some(rom) = &rom {
        // DRAM geometry check through core 0's view: a store at 0x1fff0000 must
        // land at 0x0fff0000 with one rank and stay apart with two.
        let probe = [0x5a, 0x17, 0xc0, 0xde];
        board.write_memory(0, 0x1fff_0000, &probe)?;
        let mut low = [0; 4];
        board.read_memory(0, 0x0fff_0000, &mut low)?;
        println!(
            "DRAM geometry: {} rank(s); 0x1fff0000 {} 0x0fff0000",
            rom.ranks,
            if low == probe { "aliases" } else { "is apart from" }
        );
        board.write_memory(0, 0x1fff_0000, &[0; 4])?;
        board.write_memory(0, 0x0fff_0000, &[0; 4])?;
    }

    // --break PC[,PC..]: log each core's arrival at these addresses and continue.
    let mut breaks: Vec<u64> = match take("--break") {
        Some(list) => list
            .split(',')
            .map(|a| u64::from_str_radix(a.trim_start_matches("0x"), 16))
            .collect::<Result<_, _>>()
            .map_err(|_| "--break addresses are hexadecimal")?,
        None => vec![],
    };
    // --poke-on PC:ADDRESS:MASK: OR MASK into the byte at ADDRESS whenever a
    // core reaches PC (all hexadecimal).
    let pokes: Vec<(u64, u64, u8)> = match take("--poke-on") {
        Some(list) => list
            .split(',')
            .map(|item| {
                let parts: Vec<u64> = item
                    .split(':')
                    .map(|p| u64::from_str_radix(p.trim_start_matches("0x"), 16))
                    .collect::<Result<_, _>>()
                    .map_err(|_| "--poke-on fields are hexadecimal")?;
                match parts[..] {
                    [pc, address, mask] => Ok((pc, address, mask as u8)),
                    _ => Err("--poke-on takes PC:ADDRESS:MASK"),
                }
            })
            .collect::<Result<_, _>>()?,
        None => vec![],
    };
    // --set-on PC:ADDRESS:VALUE[,..] (hex): set the byte at ADDRESS whenever a core reaches PC.
    let sets: Vec<(u64, u64, u8)> = match take("--set-on") {
        Some(list) => list
            .split(',')
            .map(|item| {
                let parts: Vec<u64> = item
                    .split(':')
                    .map(|p| u64::from_str_radix(p.trim_start_matches("0x"), 16))
                    .collect::<Result<_, _>>()
                    .map_err(|_| "--set-on fields are hexadecimal")?;
                match parts[..] {
                    [pc, address, value] => Ok((pc, address, value as u8)),
                    _ => Err("--set-on takes PC:ADDRESS:VALUE"),
                }
            })
            .collect::<Result<_, _>>()?,
        None => vec![],
    };
    // --force-byte ADDRESS:VALUE[,..] (hex): hold the byte at ADDRESS at VALUE
    // from --force-from N (decimal, default 0) on. The byte is rewritten
    // before every slice of --force-every N instructions (default 20000), so
    // a firmware store holds for at most one slice. Each correction counts in
    // the summary at the end.
    let forces: Vec<(u64, u8)> = match take("--force-byte") {
        Some(list) => list
            .split(',')
            .map(|item| {
                let parts: Vec<u64> = item
                    .split(':')
                    .map(|p| u64::from_str_radix(p.trim_start_matches("0x"), 16))
                    .collect::<Result<_, _>>()
                    .map_err(|_| "--force-byte fields are hexadecimal")?;
                match parts[..] {
                    [address, value] if value <= 0xff => Ok((address, value as u8)),
                    _ => Err("--force-byte takes ADDRESS:VALUE"),
                }
            })
            .collect::<Result<_, _>>()?,
        None => vec![],
    };
    let force_from: u64 = take("--force-from")
        .map(|n| n.parse())
        .transpose()
        .map_err(|_| "--force-from is decimal")?
        .unwrap_or(0);
    let force_every: u64 = take("--force-every")
        .map(|n| n.parse())
        .transpose()
        .map_err(|_| "--force-every is decimal")?
        .unwrap_or(20000)
        .max(1);
    let mut force_fixes = vec![0u64; forces.len()];
    let mut pokes = pokes;
    // Encoded as pokes with bit 8 of the mask: a set rather than an OR.
    pokes.extend(sets.iter().map(|&(pc, address, value)| (pc, address, value)));
    let set_count = sets.len();
    // Only --break (and --watch-arm) addresses print the full break line;
    // poke and set points stay quiet after their first hit.
    let mut logged: std::collections::BTreeSet<u64> = breaks.iter().copied().collect();
    breaks.extend(pokes.iter().map(|&(pc, _, _)| pc));
    let only_pokes = logged.is_empty();
    // --poke-log-every N (decimal): also print every Nth hit of each poke or
    // set (default: only the first; a hit count per entry prints at the end).
    let poke_log_every: u64 = take("--poke-log-every")
        .map(|n| n.parse())
        .transpose()
        .map_err(|_| "--poke-log-every is decimal")?
        .unwrap_or(0);
    let mut poke_hits = vec![(0u64, 0u64); pokes.len()];
    // --press-at AT:CHANNEL:SAMPLE:HOLD[,..] (decimal): hold an ADC channel at a
    // sample from instruction AT for HOLD instructions, then restore it.
    let declared_adc: Vec<u16> = resolved
        .hardware_inputs()?
        .and_then(|inputs| inputs.reset.adc_input.map(|adc| adc.samples))
        .unwrap_or_default()
        .iter()
        .map(|&sample| sample as u16)
        .collect();
    let mut presses: Vec<(u64, usize, u16)> = vec![];
    for item in take("--press-at").iter().flat_map(|list| list.split(',').map(str::to_owned).collect::<Vec<_>>()) {
        let parts: Vec<u64> = item
            .split(':')
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| "--press-at fields are decimal")?;
        let [at, channel, sample, hold] = parts[..] else {
            return Err("--press-at takes AT:CHANNEL:SAMPLE:HOLD".into());
        };
        let channel = channel as usize;
        let declared = *declared_adc.get(channel).ok_or("--press-at channel is not declared")?;
        presses.push((at, channel, sample as u16));
        presses.push((at + hold, channel, declared));
    }
    // --gpio-at AT:BANK:PIN:LEVEL[,..] (decimal): set a GPIO input level at instruction AT.
    for item in take("--gpio-at").iter().flat_map(|list| list.split(',').map(str::to_owned).collect::<Vec<_>>()) {
        let parts: Vec<u64> = item
            .split(':')
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| "--gpio-at fields are decimal")?;
        let [at, bank, pin, level] = parts[..] else {
            return Err("--gpio-at takes AT:BANK:PIN:LEVEL".into());
        };
        // Encoded in the press list as channel 1000 + bank * 16 + pin.
        presses.push((at, 1000 + (bank * 16 + pin) as usize, level as u16));
    }
    // --key-at AT:NAME:HOLD[,..] (AT and HOLD decimal): press a named key from
    // xpro2-511-keys.json (for example Q, MENU/OK, Fn) at instruction AT for
    // HOLD instructions. ADC keys hold their window's sample; GPIO keys go low.
    let key_table: serde_json::Value = serde_json::from_str(include_str!("xpro2-511-keys.json"))
        .map_err(|e| e.to_string())?;
    for item in take("--key-at").iter().flat_map(|list| list.split(',').map(str::to_owned).collect::<Vec<_>>()) {
        let parts: Vec<&str> = item.split(':').collect();
        let [at, name, hold] = parts[..] else {
            return Err("--key-at takes AT:NAME:HOLD".into());
        };
        let (at, hold): (u64, u64) = (
            at.parse().map_err(|_| "--key-at AT is decimal")?,
            hold.parse().map_err(|_| "--key-at HOLD is decimal")?,
        );
        let key = key_table["keys"]
            .as_array()
            .and_then(|keys| keys.iter().find(|k| k["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(name))))
            .ok_or(format!("--key-at: no key named {name} in xpro2-511-keys.json"))?;
        let pair = |field: &str| key[field].as_array().map(|v| (v[0].as_u64().unwrap_or(0), v[1].as_u64().unwrap_or(0)));
        if let Some((channel, sample)) = pair("adc") {
            let channel = channel as usize;
            let declared = *declared_adc.get(channel).ok_or("--key-at ADC channel is not declared")?;
            presses.push((at, channel, sample as u16));
            presses.push((at + hold, channel, declared));
        } else if let Some((bank, pin)) = pair("gpio") {
            presses.push((at, 1000 + (bank * 16 + pin) as usize, 0));
            presses.push((at + hold, 1000 + (bank * 16 + pin) as usize, 1));
        }
    }
    // --sub-cpu-at AT:REGISTER:VALUE[,..] (AT decimal, REGISTER and VALUE hex):
    // set a register of the sub-CPU peer (serial2) at instruction AT. The
    // X-Pro2 power switch is register 0x60 bit 0, set while switched off
    // (5.11 reads it through 0xb2dae0(5) into 0xe29a90).
    for item in take("--sub-cpu-at").iter().flat_map(|list| list.split(',').map(str::to_owned).collect::<Vec<_>>()) {
        let parts: Vec<&str> = item.split(':').collect();
        let [at, register, value] = parts[..] else {
            return Err("--sub-cpu-at takes AT:REGISTER:VALUE".into());
        };
        let at: u64 = at.parse().map_err(|_| "--sub-cpu-at AT is decimal")?;
        let hex = |t: &str| u16::from_str_radix(t.trim_start_matches("0x"), 16).map_err(|_| "--sub-cpu-at register and value are hex".to_string());
        let (register, value) = (hex(register)?, hex(value)?);
        if register > 0x7f || value > 0xff {
            return Err("--sub-cpu-at register is 0..0x7f and value a byte".into());
        }
        // Encoded in the press list as channel 3000 + register.
        presses.push((at, 3000 + register as usize, value));
    }
    presses.sort();
    let gpio_node = nodes.get("gpio").copied();
    // --mmio-watch FROM:ADDRESS:LENGTH (hex): bus accesses in a window from instruction FROM.
    let mmio: Option<(u64, u64, u64)> = match take("--mmio-watch") {
        Some(text) => {
            let parts: Vec<u64> = text
                .split(':')
                .map(|p| u64::from_str_radix(p.trim_start_matches("0x"), 16))
                .collect::<Result<_, _>>()
                .map_err(|_| "--mmio-watch fields are hexadecimal")?;
            let [from, address, length] = parts[..] else {
                return Err("--mmio-watch takes FROM:ADDRESS:LENGTH".into());
            };
            Some((from, address, length))
        }
        None => None,
    };
    let mut mmio_active = false;
    let adc_node = nodes.get("adc").copied();
    // --break-from N: arm the breakpoints only from instruction N (decimal);
    // instruction points slow every core while armed.
    let break_from: u64 = take("--break-from")
        .map(|n| n.parse())
        .transpose()
        .map_err(|_| "--break-from is decimal")?
        .unwrap_or(0);
    // Before --break-from only the start-up pokes are armed; sets and
    // breakpoints join at N.
    let initial: Vec<u64> = if break_from > 0 {
        pokes[..pokes.len() - set_count].iter().map(|&(pc, _, _)| pc).collect()
    } else {
        breaks.clone()
    };
    let mut points: Vec<_> = if initial.is_empty() {
        vec![]
    } else {
        (0..starts.len())
            .map(|core| board.instruction_points_begin(core, initial.clone()))
            .collect::<Result<_, _>>()?
    };
    let mut armed = break_from == 0;
    let watch_arm = take("--watch-arm").is_some();
    // --break-r0-bytes HEX: how many bytes at r0 each hit prints (default 0x10).
    let r0_bytes = take("--break-r0-bytes")
        .map(|v| usize::from_str_radix(v.trim_start_matches("0x"), 16))
        .transpose()
        .map_err(|_| "--break-r0-bytes is hexadecimal")?
        .unwrap_or(0x10);
    // --break-peek ADDR:LEN[,..] (hex): bytes each hit also prints.
    let break_peeks: Vec<(u64, usize)> = take("--break-peek")
        .map(|list| {
            list.split(',')
                .map(|item| {
                    let (a, n) = item.split_once(':')?;
                    Some((u64::from_str_radix(a, 16).ok()?, usize::from_str_radix(n, 16).ok()?))
                })
                .collect::<Option<Vec<_>>>()
        })
        .unwrap_or(Some(vec![]))
        .ok_or("--break-peek takes ADDR:LEN in hex")?;
    // --break-r0 HEX: print only the hits whose r0 holds this value.
    let break_r0: Option<u64> = take("--break-r0")
        .map(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16))
        .transpose()
        .map_err(|_| "--break-r0 is hexadecimal")?;
    // --watch ADDRESS: record every access to the 4 bytes at a physical address.
    let mut watch = match take("--watch") {
        Some(address) => {
            let address = u64::from_str_radix(address.trim_start_matches("0x"), 16)
                .map_err(|_| "--watch address is hexadecimal")?;
            let maps = board.mappings().to_vec();
            let length = take("--watch-bytes")
                .and_then(|n| u64::from_str_radix(n.trim_start_matches("0x"), 16).ok())
                .unwrap_or(4);
            Some(board.memory_watch_begin(vec![(address, address + length)], 1 << 22, maps)?)
        }
        None => None,
    };
    let arm = |n| Register::Arm32(fujimod_emulator_cpu::arm::Register::R(n));
    let mut frames: BTreeMap<usize, fujimod_emulator_devices::graphics::scanout::Frame> =
        BTreeMap::new();
    let mut executed = 0;
    let mut failure = None;
    let mut dropped = false;
    // --frames-at N[,..] (decimal): also save each output's frame once N instructions ran.
    let mut frames_at: Vec<u64> = take("--frames-at")
        .map(|list| list.split(',').map(str::parse).collect::<Result<Vec<u64>, _>>())
        .transpose()
        .map_err(|_| "--frames-at counts are decimal")?
        .unwrap_or_default();
    frames_at.sort();
    let save_frame = |frame: &fujimod_emulator_devices::graphics::scanout::Frame, path: PathBuf| {
        let mut ppm = format!("P6
{} {}
255
", frame.width, frame.height).into_bytes();
        for pixel in frame.rgba.chunks_exact(4) {
            ppm.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
        println!("{}", black_bars(frame, &path));
        std::fs::write(path, ppm).map_err(|e| e.to_string())
    };
    // --host-profile FROM (decimal): profile host time per device and phase
    // from FROM instructions on; written to OUT/host-profile.json.
    let host_profile_from: Option<u64> = take("--host-profile")
        .map(|n| n.parse())
        .transpose()
        .map_err(|_| "--host-profile is decimal")?;
    let mut host_profile_started: Option<std::time::Instant> = None;
    while executed < limit {
        if host_profile_started.is_none() && host_profile_from.is_some_and(|from| executed >= from) {
            board.start_host_profile()?;
            host_profile_started = Some(std::time::Instant::now());
            println!("host profile from {executed}");
        }
        let mut result = Ok(());
        if let Some((from, address, length)) = mmio
            && !mmio_active
            && executed >= from
        {
            board.transaction_watch_begin(vec![(address, address + length)], 1 << 22)?;
            mmio_active = true;
        }
        // --watch-arm: a CPU store into the --watch range turns its PC into a
        // breakpoint (from --break-from on), so the next execution of that
        // store prints LR, r0-r3 and the stack.
        if watch_arm && armed {
            if let Some(watch) = &watch {
                let state = watch.records.borrow().state();
                let fresh: Vec<u64> = state["records"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|row| row["source"] == "cpu-write")
                    .filter_map(|row| row["pc"].as_u64())
                    .filter(|pc| !breaks.contains(pc))
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect();
                if !fresh.is_empty() {
                    for pc in &fresh {
                        println!("watch-arm {executed} store pc {pc:#x}");
                    }
                    logged.extend(fresh.iter().copied());
                    breaks.extend(fresh);
                    for (core, mut point) in std::mem::take(&mut points).into_iter().enumerate() {
                        board.instruction_points_end(core, &mut point)?;
                    }
                    points = (0..starts.len())
                        .map(|core| board.instruction_points_begin(core, breaks.clone()))
                        .collect::<Result<_, _>>()?;
                }
            }
        }
        if !armed && executed >= break_from {
            armed = true;
            for (core, mut point) in std::mem::take(&mut points).into_iter().enumerate() {
                board.instruction_points_end(core, &mut point)?;
            }
            points = (0..starts.len())
                .map(|core| board.instruction_points_begin(core, breaks.clone()))
                .collect::<Result<_, _>>()?;
            println!("breakpoints armed at {executed}");
        }
        let target = executed + step;
        while executed < target {
            let mut next_press = presses.first().map_or(target, |&(at, _, _)| at.clamp(executed + 1, target));
            if !forces.is_empty() {
                if executed >= force_from {
                    for (index, &(address, value)) in forces.iter().enumerate() {
                        let mut byte = [0];
                        board.read_physical(address, &mut byte)?;
                        if byte[0] != value {
                            board.write_physical(address, &[value])?;
                            force_fixes[index] += 1;
                            if force_fixes[index] == 1 {
                                println!("force {executed} {address:#x} {:#04x} -> {value:#04x}", byte[0]);
                            }
                        }
                    }
                    next_press = next_press.min(executed + force_every);
                } else {
                    next_press = next_press.min(force_from.max(executed + 1));
                }
            }
            result = board.run_for_instructions(next_press - executed, 1000);
            executed = board.instruction_counts().iter().sum();
            while presses.first().is_some_and(|&(at, _, _)| at <= executed) {
                let (_, channel, sample) = presses.remove(0);
                if channel >= 3000 {
                    let register = (channel - 3000) as u8;
                    let id = *nodes.get("serial2").ok_or("the board has no sub-CPU port serial2")?;
                    board.with_device_inputs::<fujimod_emulator_xpp::serial::DiscoveryPort, _>(id, |port, _| {
                        port.set_peer_register(register, sample as u8)
                    })?;
                    println!("sub-cpu {executed} register {register:#x} = {sample:#x}");
                } else if channel >= 1000 {
                    let (bank, pin) = ((channel - 1000) / 16, (channel - 1000) % 16);
                    let id = gpio_node.ok_or("the board has no GPIO node")?;
                    board.with_device_inputs::<fujimod_emulator_ip::socionext::gpio::Gpio, _>(id, |gpio, _| {
                        gpio.set_input(bank, pin, sample != 0)
                    })?;
                    println!("gpio {executed} {bank}.{pin} = {sample}");
                } else {
                    let id = adc_node.ok_or("the board has no ADC node")?;
                    board.with_device_inputs::<fujimod_emulator_xpp::adc::Converter, _>(id, |adc, _| {
                        adc.set_input(channel, sample)
                    })?;
                    println!("press {executed} ADC {channel} = {sample}");
                }
            }
            let mut hit = false;
            for (core, point) in points.iter().enumerate() {
                if let Some(pc) = point.event() {
                    hit = true;
                    let first_set = pokes.len() - set_count;
                    for (index, &(_, address, mask)) in pokes
                        .iter()
                        .enumerate()
                        .filter(|(index, p)| p.0 == pc && (armed || *index < pokes.len() - set_count))
                    {
                        let mut byte = [0];
                        board.read_physical(address, &mut byte)?;
                        let new = if index >= first_set { mask } else { byte[0] | mask };
                        board.write_physical(address, &[new])?;
                        let (hits, changed) = &mut poke_hits[index];
                        *hits += 1;
                        *changed += u64::from(new != byte[0]);
                        if *hits == 1 || (poke_log_every > 0 && *hits % poke_log_every == 0) {
                            println!("poke {executed} {address:#x} {:#04x} -> {new:#04x} hit {hits}", byte[0]);
                        }
                    }
                    // Start-up pokes drop their points once they fired; points
                    // armed by --break-from stay armed, so a set repeats at
                    // every hit in the window.
                    if !armed || (only_pokes && break_from == 0) {
                        dropped = true;
                    }
                    if !logged.contains(&pc) {
                        let current = board.read_register(core, Register::Pc).unwrap_or(0);
                        point.resume(current, pc);
                        continue;
                    }
                    let r: Vec<String> = [14, 0, 1, 2, 3]
                        .iter()
                        .map(|&n| format!("{:#x}", board.read_register(core, arm(n)).unwrap_or(0)))
                        .collect();
                    let sp = board.read_register(core, Register::Sp).unwrap_or(0);
                    let mut stack = vec![0; 0x100];
                    let mut words = vec![];
                    if board.read_memory(core, sp, &mut stack).is_ok() {
                        for chunk in stack.chunks_exact(4) {
                            let word = u32::from_le_bytes(chunk.try_into().unwrap());
                            if (0xa51000..0x2400000).contains(&word) && word & 3 == 0 {
                                words.push(format!("{word:#x}"));
                            }
                        }
                    }
                    // The words r0 points at.
                    let mut at_r0 = vec![0; r0_bytes & !3];
                    let r0 = board.read_register(core, arm(0)).unwrap_or(0);
                    let at_r0: Vec<String> = match board.read_memory(core, r0, &mut at_r0) {
                        Ok(()) => at_r0
                            .chunks_exact(4)
                            .map(|w| format!("{:#x}", u32::from_le_bytes(w.try_into().unwrap())))
                            .collect(),
                        Err(_) => vec![],
                    };
                    // The first word r1 points at, as a message header.
                    let mut header = [0; 4];
                    let r1 = board.read_register(core, arm(1)).unwrap_or(0);
                    let header = board
                        .read_memory(core, r1, &mut header)
                        .map_or(0, |()| u32::from_le_bytes(header));
                    let r0_value = board.read_register(core, arm(0)).unwrap_or(0);
                    let peeks: Vec<String> = break_peeks
                        .iter()
                        .map(|&(address, length)| {
                            let mut bytes = vec![0; length];
                            match board.read_memory(core, address, &mut bytes) {
                                Ok(()) => format!(
                                    "{address:#x}={}",
                                    bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
                                ),
                                Err(_) => format!("{address:#x}=?"),
                            }
                        })
                        .collect();
                    if break_r0.is_none_or(|want| want == r0_value) { println!(
                        "break {executed} core {core} pc {pc:#x} lr/r0-r3 {} [r0] {} [r1] {header:#x} peek {} stack {}",
                        r.join(" "),
                        at_r0.join(" "),
                        peeks.join(" "),
                        words.join(" ")
                    ); }
                    let current = board.read_register(core, Register::Pc).unwrap_or(0);
                    point.resume(current, pc);
                }
            }
            if dropped {
                // Poke-only points have done their work; their checks slow every core.
                for (core, mut point) in std::mem::take(&mut points).into_iter().enumerate() {
                    board.instruction_points_end(core, &mut point)?;
                }
                dropped = false;
            }
            // A --force-byte slice that ends without a hit keeps running to
            // the step target, so it prints no extra progress line.
            if result.is_err() || !hit && (forces.is_empty() || executed >= target) {
                break;
            }
        }
        for frame in board.take_frames() {
            frames.insert(frame.output, frame);
        }
        while frames_at.first().is_some_and(|&at| at <= executed) {
            let at = frames_at.remove(0);
            for frame in frames.values() {
                save_frame(frame, out.join(format!("output{}-{at}.ppm", frame.output)))?;
            }
        }
        let pcs: Vec<String> = (0..starts.len())
            .map(|core| {
                let read = |register| {
                    board
                        .read_register(core, register)
                        .map_or("?".into(), |value| format!("{value:#x}"))
                };
                format!(
                    "{}/lr {}",
                    read(Register::Pc),
                    read(Register::Arm32(fujimod_emulator_cpu::arm::Register::R(14)))
                )
            })
            .collect();
        let sequences: Vec<String> = frames
            .values()
            .map(|f| format!("{}:{}", f.output, f.sequence))
            .collect();
        println!("{executed} pc {} frames {}", pcs.join(","), sequences.join(","));
        if let Err(error) = result {
            failure = Some(error);
            break;
        }
    }
    for frame in frames.values() {
        let mut ppm = format!("P6\n{} {}\n255\n", frame.width, frame.height).into_bytes();
        // Scanout pixels are BGRA.
        for pixel in frame.rgba.chunks_exact(4) {
            ppm.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
        let path = out.join(format!("output{}.ppm", frame.output));
        println!("{}", black_bars(frame, &path));
        std::fs::write(path, ppm).map_err(|e| e.to_string())?;
    }
    // The last value written to each watched register, for --osd-layers.
    let mut written: BTreeMap<u64, u64> = BTreeMap::new();
    if mmio_active {
        let batch = board.transaction_watch_end()?;
        for t in batch.transactions.iter().filter(|t| t.operation == "write") {
            written.insert(t.address, t.value);
        }
        let mut counts: BTreeMap<(u64, String, u64), (u64, u64, u64)> = BTreeMap::new();
        for t in &batch.transactions {
            let entry = counts.entry((t.address, t.operation.to_string(), t.pc)).or_insert((0, t.tick, t.value));
            entry.0 += 1;
            entry.2 = t.value;
        }
        for ((address, operation, pc), (count, first, last)) in counts {
            println!("mmio {address:#x} {operation} pc {pc:#x} count {count} first tick {first} last value {last:#x}");
        }
        println!("mmio omitted {}", batch.omitted);
    }
    if let Some(mut watch) = watch.take() {
        let state = watch.records.borrow().state();
        for row in state["records"].as_array().into_iter().flatten() {
            if row["source"] != "cpu-fetch" {
                println!("watch {row}");
            }
        }
        board.memory_watch_end(&mut watch)?;
    }
    // Flash array writes at the stop: every completed erase and page program,
    // and the 4 KiB granules that now differ from the input image.
    if let Some(&id) = nodes.get("flash") {
        let (writes, rewritten) = board.with_device::<fujimod_emulator_xpp::flash::FlashController, _>(id, |flash| {
            (flash.array_writes().to_vec(), flash.rewritten())
        })?;
        let erases = writes.iter().filter(|w| w.0).count();
        println!("flash erases {erases} programs {} rewritten granules {}", writes.len() - erases, rewritten.len());
        for (erase, offset, size) in writes.iter().take(64) {
            println!("flash {} {offset:#x} {size:#x}", if *erase { "erase" } else { "program" });
        }
        for offset in rewritten.iter().take(64) {
            println!("flash rewritten {offset:#x}");
        }
    }
    // --card-out DIR: every file on the emulated SD card at the stop, written
    // under DIR at its card path (FAT32 read back from the card's sectors).
    if let Some(dir) = &card_out {
        use fujimod_emulator_storage::fat::{CardEntry, CardEntryKind, Reader};
        let id = *nodes.get("sd").ok_or("the board has no SD node")?;
        let card = board.with_device::<fujimod_emulator_xpp::sd::Controller, _>(id, |sd| {
            use fujimod_emulator_devices::Device;
            sd.card_slot().map(|slot| slot.card().clone())
        })?
        .ok_or("the SD node has no card slot")?;
        if let Some(start) = &card_at_start {
            let before: BTreeMap<u32, &[u8]> = start.nonzero_sectors().collect();
            let after: BTreeMap<u32, &[u8]> = card.nonzero_sectors().collect();
            let changed: Vec<u32> = before
                .keys()
                .chain(after.keys())
                .copied()
                .collect::<std::collections::BTreeSet<u32>>()
                .into_iter()
                .filter(|lba| before.get(lba) != after.get(lba))
                .collect();
            println!("card sectors changed by the run {}", changed.len());
            for lba in changed.iter().take(32) {
                println!("card changed sector {lba:#x}");
            }
        }
        let reader = Reader::new(&card)?;
        fn export(reader: &Reader<'_>, entries: &[CardEntry], dir: &std::path::Path) -> Result<(), String> {
            for entry in entries {
                let local = entry.path.trim_start_matches('/').split('/').fold(dir.to_path_buf(), |p, part| p.join(part));
                match entry.kind {
                    CardEntryKind::Directory => {
                        std::fs::create_dir_all(&local).map_err(|e| e.to_string())?;
                        export(reader, &entry.children, dir)?;
                    }
                    CardEntryKind::File => {
                        let bytes = if entry.bytes == 0 { vec![] } else { reader.read(&entry.path, entry.bytes as usize)? };
                        if let Some(parent) = local.parent() {
                            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                        }
                        std::fs::write(&local, &bytes).map_err(|e| e.to_string())?;
                        println!("card out {} {} bytes", entry.path, bytes.len());
                    }
                }
            }
            Ok(())
        }
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        export(&reader, &reader.tree()?, dir)?;
    }
    // --transmit-dump: the transmit unit's recorded transfers, to OUT/transmit-NNN-chC.bin.
    if take("--transmit-dump").is_some() {
        let id = *nodes.get("transmit-unit").ok_or("no transmit-unit node")?;
        let transfers = board.with_device::<fujimod_emulator_xpp::sink::Sink, _>(id, |sink| sink.transfers())?;
        for (n, (channel, bytes)) in transfers.iter().enumerate() {
            std::fs::write(out.join(format!("transmit-{n:03}-ch{channel}.bin")), bytes).map_err(|e| e.to_string())?;
        }
        println!("transmit transfers {}", transfers.len());
    }
    // --serial NODE: a serial port's register-file peer at the stop.
    if let Some(name) = take("--serial") {
        let id = *nodes.get(&name).ok_or(format!("no node {name}"))?;
        let saved = board.with_device::<fujimod_emulator_xpp::serial::DiscoveryPort, _>(id, |port| {
            fujimod_emulator_devices::Device::save(port)
        })?;
        println!("serial {name} peer {}", saved["peer"]);
    }
    // --dump ADDRESS:LENGTH: physical memory at the stop, to OUT/dump-ADDRESS.bin.
    if let Some(spec) = take("--dump") {
        let (address, length) = spec.split_once(':').ok_or("--dump takes ADDRESS:LENGTH")?;
        let address = u64::from_str_radix(address.trim_start_matches("0x"), 16)
            .map_err(|_| "--dump address is hexadecimal")?;
        let length = usize::from_str_radix(length.trim_start_matches("0x"), 16)
            .map_err(|_| "--dump length is hexadecimal")?;
        let mut bytes = vec![0; length];
        board.read_physical(address, &mut bytes)?;
        std::fs::write(out.join(format!("dump-{address:x}.bin")), bytes)
            .map_err(|e| e.to_string())?;
    }
    // --osd-layers: at the stop, save every enabled OSD layer of both display
    // outputs at the layer's own size (not clipped to the output's active area),
    // as DIR/osd-<output base>-<layer>.ppm over black. The EVF and OVF canvases
    // are larger than the rear panel's 960x640, so the scanout frame crops them.
    if take("--osd-layers").is_some() {
        // Display output register windows and offsets (framebuffer-xpp): layer
        // enable +0x200, sizes +0x220, buffers +0x230, output size +0x014. The
        // values are the last writes seen by --mmio-watch, which must cover them
        // from early on (e.g. --mmio-watch 0:fff59000:e000).
        if !mmio_active {
            return Err("--osd-layers needs --mmio-watch over the display outputs".into());
        }
        for base in [0xfff5_9000u64, 0xfff6_4000] {
            let word = |offset: u64| written.get(&(base + offset)).copied().unwrap_or(0) as u32;
            let enable = word(0x200);
            println!("osd {base:#x} control {:#x} output size {:#x} layers {enable:#x}", word(0), word(0x14));
            for layer in (0..4u64).filter(|n| enable & 1 << n != 0) {
                let (size, buffer) = (word(0x220 + 4 * layer), word(0x230 + 4 * layer));
                let (w, h) = ((size >> 16) + 1, (size & 0xffff) + 1);
                if size == 0 || buffer == 0 || w > 4096 || h > 4096 {
                    continue;
                }
                let mut bgra = vec![0; w as usize * h as usize * 4];
                board.read_physical(u64::from(buffer), &mut bgra)?;
                let mut ppm = format!("P6
{w} {h}
255
").into_bytes();
                for pixel in bgra.chunks_exact(4) {
                    ppm.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
                }
                let name = format!("osd-{base:x}-{layer}.ppm");
                println!("osd {base:#x} layer {layer} {w}x{h} buffer {buffer:#x} -> {name}");
                std::fs::write(out.join(name), ppm).map_err(|e| e.to_string())?;
            }
        }
    }
    // --peek ADDRESS[,ADDRESS..]: 16 bytes at each physical address at the stop.
    for address in take("--peek").iter().flat_map(|list| list.split(',').map(str::to_owned).collect::<Vec<_>>()) {
        // `*POINTER+OFFSET` reads through the word at POINTER.
        let address = match address.strip_prefix('*') {
            Some(rest) => {
                let (pointer, offset) = rest.split_once('+').unwrap_or((rest, "0"));
                let pointer = u64::from_str_radix(pointer.trim_start_matches("0x"), 16)
                    .map_err(|_| format!("--peek pointer {pointer}"))?;
                let offset = u64::from_str_radix(offset.trim_start_matches("0x"), 16)
                    .map_err(|_| format!("--peek offset {offset}"))?;
                let mut word = [0; 4];
                board.read_physical(pointer, &mut word)?;
                u64::from(u32::from_le_bytes(word)) + offset
            }
            None => u64::from_str_radix(address.trim_start_matches("0x"), 16)
                .map_err(|_| format!("--peek address {address}"))?,
        };
        let mut bytes = [0; 16];
        board.read_physical(address, &mut bytes)?;
        let hex: Vec<String> = bytes.iter().map(|b| format!("{b:02x}")).collect();
        println!("peek {address:#x}: {}", hex.join(" "));
    }
    if let Some(started) = host_profile_started {
        let mut profile = board.host_profile();
        profile["wall_seconds"] = serde_json::json!(started.elapsed().as_secs_f64());
        std::fs::write(out.join("host-profile.json"), serde_json::to_string_pretty(&profile).unwrap())
            .map_err(|e| e.to_string())?;
    }
    for (&(pc, address, value), &(hits, changed)) in pokes.iter().zip(&poke_hits) {
        if hits > 0 {
            println!("poke summary pc {pc:#x} {address:#x} {value:#04x} hits {hits} changed {changed}");
        }
    }
    for (&(address, value), fixes) in forces.iter().zip(&force_fixes) {
        println!("force summary {address:#x} {value:#04x} corrected {fixes}");
    }
    match failure {
        Some(error) => {
            // Interrupts in service and pending at the stop (GICD_ISACTIVER, GICD_ISPENDR).
            for (name, offset) in [("enabled", 0x100), ("active", 0x300), ("pending", 0x200)] {
                let mut lines = vec![];
                for word in 0..32u64 {
                    let mut bytes = [0; 4];
                    match board.read_physical(distributor + offset + 4 * word, &mut bytes) {
                        Ok(()) => {
                            let bits = u32::from_le_bytes(bytes);
                            lines.extend(
                                (0..32).filter(|b| bits >> b & 1 != 0).map(|b| 32 * word + b),
                            );
                        }
                        Err(error) => {
                            println!("GIC read: {error}");
                            break;
                        }
                    }
                }
                println!("{name} interrupts {lines:?}");
            }
            // Code-like words on each core's stack, innermost first: a rough backtrace.
            for core in 0..starts.len() {
                let cpsr = board
                    .read_register(core, Register::Arm32(fujimod_emulator_cpu::arm::Register::Cpsr))
                    .unwrap_or(0);
                let sp = board.read_register(core, Register::Sp).unwrap_or(0);
                let mut stack = vec![0; 0x200];
                let mut words = vec![];
                if board.read_memory(core, sp, &mut stack).is_ok() {
                    for chunk in stack.chunks_exact(4) {
                        let word = u32::from_le_bytes(chunk.try_into().unwrap());
                        if (0x40000..0x0200_0000).contains(&word) && word & 3 == 0 {
                            words.push(format!("{word:#x}"));
                        }
                    }
                }
                println!("core {core} cpsr {cpsr:#x} sp {sp:#x} stack {}", words.join(" "));
            }
            println!("stopped after {executed} instructions: {error}");
            std::process::exit(1);
        }
        None => println!("ran {executed} instructions"),
    }
    Ok(())
}

/// One line per saved frame: how many fully black columns (left, right) and
/// rows (top, bottom) border the picture, to see black side bars such as a
/// letterboxed live view. "Black" is every channel at most 16.
fn black_bars(frame: &fujimod_emulator_devices::graphics::scanout::Frame, path: &std::path::Path) -> String {
    let (width, height) = (frame.width as usize, frame.height as usize);
    let dark = |x: usize, y: usize| {
        let p = &frame.rgba[(y * width + x) * 4..][..3];
        p.iter().all(|&c| c <= 16)
    };
    let column = |x: usize| (0..height).all(|y| dark(x, y));
    let row = |y: usize| (0..width).all(|x| dark(x, y));
    let left = (0..width).take_while(|&x| column(x)).count();
    let right = if left == width { 0 } else { (0..width).rev().take_while(|&x| column(x)).count() };
    let top = (0..height).take_while(|&y| row(y)).count();
    let bottom = if top == height { 0 } else { (0..height).rev().take_while(|&y| row(y)).count() };
    let name = path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
    format!("bars {name} {width}x{height} left {left} right {right} top {top} bottom {bottom}")
}
