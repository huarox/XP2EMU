//! Shared by the X-Processor Pro examples: the hand-over from the boot ROM
//! phase (`xpp_rom_start`) to the firmware phase on the graph board.
use fujimod_emulator::board::factory;
use std::path::Path;

/// DDR controller word the boot ROM programs from `ffsys.bin`: bits 8..9
/// enable the two ranks (block A of the X-Pro2 flash writes 0x101, block B
/// 0x301; `ffsys.bin` +0x4c8 lands at controller +0x2c8).
const RANK_WORD: &str = "712";
/// Size of the address window one rank serves when only one is enabled: the
/// X-Pro2 with DRAM block A loses address bit 28 (frame buffer 0x124d0000
/// lands on 0x024d0000).
const RANK_BIT: u64 = 1 << 28;

/// The RAM image and the enabled ranks a boot ROM phase left in `dir`.
pub struct RomStart {
    pub image: Vec<u8>,
    pub ranks: u32,
    pub instructions: u64,
}

pub fn rom_start(dir: &Path) -> Result<RomStart, String> {
    let image = std::fs::read(dir.join("ram.bin")).map_err(|e| format!("ram.bin: {e}"))?;
    let text = std::fs::read_to_string(dir.join("rom-start.json"))
        .map_err(|e| format!("rom-start.json: {e}"))?;
    let report: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    if report["ram_equals_ffboot"] != true {
        return Err("the ROM phase did not load ffboot.bin exactly".into());
    }
    let word = report["devices"]["xpp-boot"]["dram"]["words"][RANK_WORD]
        .as_u64()
        .ok_or("the ROM phase recorded no DDR rank word")?;
    let ranks = ((word >> 8) & 3).count_ones();
    if ranks == 0 {
        return Err("the ROM programmed no DDR rank".into());
    }
    Ok(RomStart {
        image,
        ranks,
        instructions: report["instructions"].as_u64().unwrap_or(0),
    })
}

/// With one rank enabled, the first DRAM bank ignores address bit 28: every
/// processor and DMA view of `[0, bank)` maps a 256 MiB window with bit 28 set
/// onto the window below it.
pub fn apply_ranks(graph: &mut factory::Graph, ranks: u32, bank: u64) -> Result<(), String> {
    if ranks == 2 {
        return Ok(());
    }
    let split = |address: u64, physical: u64, size: u64| -> Vec<(u64, u64, u64)> {
        if physical >= bank {
            return vec![(address, physical, size)];
        }
        let mut out = vec![];
        let mut offset = 0;
        while offset < size {
            let at = physical + offset;
            let chunk = (RANK_BIT - at % RANK_BIT).min(size - offset);
            out.push((address + offset, at & !RANK_BIT, chunk));
            offset += chunk;
        }
        out
    };
    graph.mappings = graph
        .mappings
        .drain(..)
        .flat_map(|m| {
            split(m.address, m.physical, m.size as u64)
                .into_iter()
                .map(move |(address, physical, size)| factory::MemoryMap {
                    core: m.core,
                    address,
                    physical,
                    size: size as usize,
                    permissions: m.permissions,
                })
        })
        .collect();
    graph.dma_mappings = graph
        .dma_mappings
        .drain(..)
        .flat_map(|m| {
            split(m.address, m.physical, m.size as u64)
                .into_iter()
                .map(move |(address, physical, size)| fujimod_emulator::board::memory::BusMapping {
                    address,
                    physical,
                    size: size as usize,
                    permissions: m.permissions,
                })
        })
        .collect();
    Ok(())
}

/// The configuration assets a run's hardware inputs name, read from
/// `configurations/emulator/assets/NAME.bin` of this checkout.
pub fn configuration_assets(
    resolved: &fujimod_catalog_resolution::ResolvedConfiguration,
) -> Result<std::collections::BTreeMap<String, Vec<u8>>, String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configurations/emulator/assets");
    let mut assets = std::collections::BTreeMap::new();
    let Some(inputs) = resolved.hardware_inputs()? else {
        return Ok(assets);
    };
    for buffer in inputs.reset.zone_statistics.iter().flat_map(|z| z.buffers.iter()) {
        let path = root.join(format!("{}.bin", buffer.asset));
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        assets.insert(buffer.asset.clone(), bytes);
    }
    Ok(assets)
}
