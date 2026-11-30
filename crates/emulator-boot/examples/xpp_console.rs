//! A local control console for an X-Processor Pro board: the LCD, run control
//! and raw physical inputs in a browser page served on 127.0.0.1.
//!
//! The board starts as `xpp_card_start` starts it: a card image (`--card`) or
//! the flash loader (`--start flash`) at RAM 0, with the flash aperture backed
//! by the registered update (`--update`) or a raw flash image (`--flash`).
//!
//! ```text
//! cargo run --release -p fujimod-emulator-boot --example xpp_console -- \
//!     --configuration xpro2-511 --overlay xpro2-511-rec \
//!     --start flash --flash FLASH.BIN --port 8640
//! ```
//!
//! The page needs no script: the LCD frame reloads itself, and every control
//! is a form. A press holds an ADC channel at a sample, or a GPIO pin at a
//! level, for a number of instructions and then restores the declared input.
//! Pokes write a 32-bit word to physical memory. Nothing here maps camera
//! keys to inputs; the inputs are the board's declared ADC channels and GPIO
//! pins.
use fujimod_catalog_resolution::ResolvedConfiguration;
use fujimod_emulator::board::bus::Mode;
use fujimod_emulator_boot::graph::ProcessorStart;
use fujimod_emulator_boot::xpp::{Inputs, assemble};
use fujimod_emulator_cpu::{ExecutionPolicy, Register};
use fujimod_emulator_ip::socionext::gpio::Gpio;
use fujimod_emulator_xpp::adc::Converter;
use fujimod_emulator_xpp::board::{Spec, build};
use std::collections::BTreeMap;

#[path = "xpp_common/mod.rs"]
mod xpp_common;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;

const CARD_WAIT: u64 = 0x3fff_f000;
const UPDATE_BIAS: usize = 0x25c;
const LOADER: std::ops::Range<usize> = 0x20000..0x30000;
/// Instructions run between two looks at the network.
const SLICE: u64 = 2_000_000;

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

/// A held input and the instruction count at which it is restored.
enum Release {
    Adc { channel: usize, sample: u16 },
    Gpio { bank: usize, pin: usize, high: bool },
}

struct Console {
    board: fujimod_emulator::board::Board,
    nodes: BTreeMap<String, usize>,
    cores: usize,
    running: bool,
    failure: Option<String>,
    frame: Option<fujimod_emulator_devices::graphics::scanout::Frame>,
    frames: u64,
    adc: Vec<u16>,
    gpio: Vec<u16>,
    releases: Vec<(u64, Release)>,
    log: Vec<String>,
    out: PathBuf,
    /// Start-up pokes: OR a mask into a byte whenever a core reaches a PC.
    pokes: Vec<(u64, u64, u8)>,
    /// Named keys: (name, form action, form fields).
    keys: Vec<(String, &'static str, Vec<(&'static str, u64)>)>,
    points: Vec<Box<fujimod_emulator::board::observation::InstructionPoints>>,
}

impl Console {
    fn executed(&self) -> u64 {
        self.board.instruction_counts().iter().sum()
    }
    fn set_adc(&mut self, channel: usize, sample: u16) -> Result<(), String> {
        let id = *self.nodes.get("adc").ok_or("the board has no ADC node")?;
        self.board
            .with_device_inputs::<Converter, _>(id, |adc, _| adc.set_input(channel, sample))
    }
    fn set_gpio(&mut self, bank: usize, pin: usize, high: bool) -> Result<(), String> {
        let id = *self.nodes.get("gpio").ok_or("the board has no GPIO node")?;
        self.board
            .with_device_inputs::<Gpio, _>(id, |gpio, _| gpio.set_input(bank, pin, high))
    }
    fn note(&mut self, line: String) {
        println!("{line}");
        self.log.push(line);
        let excess = self.log.len().saturating_sub(12);
        self.log.drain(..excess);
    }
    fn run_slice(&mut self) {
        let executed = self.executed();
        let next_release = self.releases.iter().map(|(at, _)| *at).min();
        let count = next_release.map_or(SLICE, |at| at.saturating_sub(executed).clamp(1, SLICE));
        if let Err(error) = self.board.run_for_instructions(count, 1000) {
            self.running = false;
            self.note(format!("stopped at {}: {error}", self.executed()));
            self.failure = Some(error);
        }
        let mut hits = vec![];
        for (core, point) in self.points.iter().enumerate() {
            if let Some(pc) = point.event() {
                hits.push((core, pc));
            }
        }
        for (core, pc) in hits {
            for &(_, address, mask) in self.pokes.clone().iter().filter(|&&(at, _, _)| at == pc) {
                let mut byte = [0];
                if self.board.read_physical(address, &mut byte).is_ok()
                    && self.board.write_physical(address, &[byte[0] | mask]).is_ok()
                {
                    self.note(format!("poke at {pc:#x}: {address:#x} |= {mask:#04x}"));
                }
            }
            let current = self.board.read_register(core, Register::Pc).unwrap_or(0);
            self.points[core].resume(current, pc);
        }
        // The pokes are start-up state: once one has fired, drop the points,
        // whose per-instruction checks slow every core.
        if self.log.iter().any(|line| line.starts_with("poke at")) && !self.points.is_empty() {
            for (core, mut point) in std::mem::take(&mut self.points).into_iter().enumerate() {
                if let Err(error) = self.board.instruction_points_end(core, &mut point) {
                    self.note(format!("instruction points: {error}"));
                }
            }
        }
        for frame in self.board.take_frames() {
            if frame.output == 0 {
                self.frames += 1;
                self.frame = Some(frame);
            }
        }
        let now = self.executed();
        let due: Vec<Release> = {
            let (due, keep): (Vec<_>, Vec<_>) =
                self.releases.drain(..).partition(|(at, _)| *at <= now);
            self.releases = keep;
            due.into_iter().map(|(_, release)| release).collect()
        };
        for release in due {
            let result = match release {
                Release::Adc { channel, sample } => self.set_adc(channel, sample),
                Release::Gpio { bank, pin, high } => self.set_gpio(bank, pin, high),
            };
            if let Err(error) = result {
                self.note(format!("release failed: {error}"));
            }
        }
    }
    fn bmp(&self) -> Vec<u8> {
        let Some(frame) = &self.frame else {
            return bmp_image(1, 1, &[0, 0, 0, 0]);
        };
        bmp_image(frame.width, frame.height, &frame.rgba)
    }
    fn status(&self) -> String {
        let pcs: Vec<String> = (0..self.cores)
            .map(|core| {
                self.board
                    .read_register(core, Register::Pc)
                    .map_or("?".into(), |pc| format!("{pc:#x}"))
            })
            .collect();
        format!(
            "{} instructions, {}, LCD frames {}, PCs {}{}",
            self.executed(),
            if self.running { "running" } else { "paused" },
            self.frames,
            pcs.join(" "),
            self.failure
                .as_ref()
                .map_or(String::new(), |f| format!(", stopped: {f}")),
        )
    }
    fn handle(&mut self, method: &str, path: &str, form: &BTreeMap<String, String>) -> Response {
        let number = |key: &str| -> Result<u64, String> {
            let text = form.get(key).ok_or(format!("missing {key}"))?;
            match text.strip_prefix("0x") {
                Some(hex) => u64::from_str_radix(hex, 16),
                None => text.parse(),
            }
            .map_err(|_| format!("{key} is not a number"))
        };
        let result: Result<(), String> = match (method, path) {
            ("GET", "/") => return Response::html(self.page()),
            ("GET", "/screen") => return Response::html(SCREEN.into()),
            ("GET", p) if p.starts_with("/lcd.bmp") => {
                return Response {
                    status: "200 OK",
                    kind: "image/bmp",
                    body: self.bmp(),
                    location: None,
                };
            }
            ("POST", "/run") => {
                self.running = self.failure.is_none();
                Ok(())
            }
            ("POST", "/pause") => {
                self.running = false;
                Ok(())
            }
            ("POST", "/step") => number("instructions").map(|count| {
                let target = self.executed() + count;
                while self.failure.is_none() && self.executed() < target {
                    self.run_slice();
                }
            }),
            ("POST", "/adc") => (|| {
                let channel = number("channel")? as usize;
                let sample = number("sample")? as u16;
                let hold = number("hold")?;
                let declared = *self.adc.get(channel).ok_or("no such ADC channel")?;
                self.set_adc(channel, sample)?;
                if hold > 0 {
                    let at = self.executed() + hold;
                    self.releases.push((at, Release::Adc { channel, sample: declared }));
                }
                self.note(format!("ADC {channel} = {sample} for {hold} instructions"));
                Ok(())
            })(),
            ("POST", "/gpio") => (|| {
                let bank = number("bank")? as usize;
                let pin = number("pin")? as usize;
                let high = number("level")? != 0;
                let hold = number("hold")?;
                let word = *self.gpio.get(bank).ok_or("no such GPIO bank")?;
                self.set_gpio(bank, pin, high)?;
                if hold > 0 {
                    let at = self.executed() + hold;
                    let declared = word >> pin & 1 != 0;
                    self.releases.push((at, Release::Gpio { bank, pin, high: declared }));
                }
                self.note(format!(
                    "GPIO {bank}.{pin} = {} for {hold} instructions",
                    u8::from(high)
                ));
                Ok(())
            })(),
            ("POST", "/poke") => (|| {
                let address = number("address")?;
                let value = number("value")? as u32;
                self.board.write_physical(address, &value.to_le_bytes())?;
                self.note(format!("poke {address:#x} = {value:#x}"));
                Ok(())
            })(),
            ("POST", "/peek") => (|| {
                let address = number("address")?;
                let mut bytes = [0; 16];
                self.board.read_physical(address, &mut bytes)?;
                let hex: Vec<String> = bytes.iter().map(|b| format!("{b:02x}")).collect();
                self.note(format!("peek {address:#x}: {}", hex.join(" ")));
                Ok(())
            })(),
            ("POST", "/save") => (|| {
                let path = self.out.join(format!("lcd-{}.bmp", self.executed()));
                std::fs::write(&path, self.bmp()).map_err(|e| e.to_string())?;
                self.note(format!("saved {}", path.display()));
                Ok(())
            })(),
            _ => return Response::text("404 Not Found", "not found".into()),
        };
        if let Err(error) = result {
            self.note(format!("{path}: {error}"));
        }
        Response::redirect("/")
    }
    fn page(&self) -> String {
        let adc: Vec<String> = self
            .adc
            .iter()
            .enumerate()
            .map(|(c, s)| format!("{c}:{s}"))
            .collect();
        let gpio: Vec<String> = self
            .gpio
            .iter()
            .enumerate()
            .map(|(b, w)| format!("{b}:{w:#06x}"))
            .collect();
        let log: String = self
            .log
            .iter()
            .rev()
            .map(|line| format!("<li>{}</li>", escape(line)))
            .collect();
        let keys: String = self
            .keys
            .iter()
            .map(|(name, action, fields)| {
                let hidden: String = fields
                    .iter()
                    .map(|(field, value)| format!("<input type=hidden name={field} value={value}>"))
                    .collect();
                format!(
                    "<form method=post action={action}>{hidden}<button>{}</button></form>",
                    escape(name)
                )
            })
            .collect();
        format!(
            include_str!("xpp_console.html"),
            keys = if keys.is_empty() { "<p>No key map (--keys).</p>".into() } else { keys },
            status = escape(&self.status()),
            adc = adc.join(" "),
            gpio = gpio.join(" "),
            log = log,
        )
    }
}

const SCREEN: &str = "<!doctype html><meta charset=utf-8><meta http-equiv=refresh content=1>\
<style>html,body{margin:0;height:100%;background:#000;overflow:hidden}img{display:block;width:100%;height:100%;object-fit:contain}</style>\
<img src=/lcd.bmp alt=LCD>";

struct Response {
    status: &'static str,
    kind: &'static str,
    body: Vec<u8>,
    location: Option<&'static str>,
}
impl Response {
    fn html(body: String) -> Self {
        Self { status: "200 OK", kind: "text/html; charset=utf-8", body: body.into_bytes(), location: None }
    }
    fn text(status: &'static str, body: String) -> Self {
        Self { status, kind: "text/plain; charset=utf-8", body: body.into_bytes(), location: None }
    }
    fn redirect(to: &'static str) -> Self {
        Self { status: "303 See Other", kind: "text/plain", body: vec![], location: Some(to) }
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// A bottom-up 24-bit BMP of BGRA scanout pixels.
fn bmp_image(width: u32, height: u32, bgra: &[u8]) -> Vec<u8> {
    let row = (width * 3).div_ceil(4) * 4;
    let size = 54 + row * height;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(b"BM");
    for word in [size, 0, 54, 40] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(height as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    for word in [0u32, row * height, 2835, 2835, 0, 0] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    for y in (0..height).rev() {
        let start = out.len();
        for x in 0..width {
            let p = 4 * (y * width + x) as usize;
            out.extend_from_slice(bgra.get(p..p + 3).unwrap_or(&[0, 0, 0]));
        }
        out.resize(start + row as usize, 0);
    }
    out
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                out.push(u8::from_str_radix(hex, 16).unwrap_or(b'?'));
                i += 2;
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn serve(console: &mut Console, mut stream: TcpStream) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(2)))?;
    let mut request = Vec::new();
    let mut buffer = [0; 4096];
    let (head_end, length) = loop {
        let n = stream.read(&mut buffer)?;
        if n == 0 {
            return Ok(());
        }
        request.extend_from_slice(&buffer[..n]);
        if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&request[..end]).to_lowercase();
            let length = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            break (end + 4, length);
        }
        if request.len() > 1 << 16 {
            return Ok(());
        }
    };
    while request.len() < head_end + length {
        let n = stream.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        request.extend_from_slice(&buffer[..n]);
    }
    let head = String::from_utf8_lossy(&request[..head_end]).into_owned();
    let mut words = head.split_whitespace();
    let method = words.next().unwrap_or("").to_string();
    let path = words.next().unwrap_or("/").to_string();
    let body = String::from_utf8_lossy(&request[head_end..]).into_owned();
    let form: BTreeMap<String, String> = body
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (decode(k), decode(v)))
        .collect();
    let response = console.handle(&method, &path, &form);
    let mut head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n",
        response.status,
        response.kind,
        response.body.len()
    );
    if let Some(location) = response.location {
        head.push_str(&format!("Location: {location}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(&response.body)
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
        (Some(update), None) => std::fs::read(update)
            .map_err(|e| format!("update: {e}"))?
            .get(UPDATE_BIAS..)
            .ok_or("update is shorter than its header")?
            .iter()
            .map(|byte| byte ^ 0xff)
            .collect::<Vec<u8>>(),
        (None, Some(path)) => std::fs::read(path).map_err(|e| format!("flash image: {e}"))?,
        _ => return Err("give exactly one of --update and --flash".into()),
    };
    let rom = take("--rom-start").map(|dir| xpp_common::rom_start(std::path::Path::new(&dir))).transpose()?;
    let image = match (take("--start").as_deref(), take("--card")) {
        _ if rom.is_some() => rom.as_ref().unwrap().image.clone(),
        (Some("flash"), None) => flash.get(LOADER).ok_or("flash image is shorter than its loader")?.to_vec(),
        (None | Some("card"), Some(path)) => std::fs::read(path).map_err(|e| format!("card image: {e}"))?,
        _ => return Err("give --card IMAGE, or --start flash without --card".into()),
    };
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
    // --keys FILE: named presses, {"keys": [{"name", "adc": [channel, sample]} |
    // {"name", "gpio": [bank, pin]}]}; a press holds 30M instructions.
    let keys = match take("--keys") {
        None => vec![],
        Some(path) => {
            let text = std::fs::read_to_string(path).map_err(|e| format!("keys: {e}"))?;
            let map: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
            let mut keys = vec![];
            for key in map["keys"].as_array().ok_or("keys file has no keys")? {
                let name = key["name"].as_str().ok_or("key without a name")?.to_string();
                let pair = |field: &str| key[field].as_array().map(|v| (v[0].as_u64(), v[1].as_u64()));
                if let Some((Some(channel), Some(sample))) = pair("adc") {
                    keys.push((name, "/adc", vec![("channel", channel), ("sample", sample), ("hold", 30_000_000)]));
                } else if let Some((Some(bank), Some(pin))) = pair("gpio") {
                    keys.push((name, "/gpio", vec![("bank", bank), ("pin", pin), ("level", 0), ("hold", 30_000_000)]));
                } else {
                    return Err(format!("key {name} has no adc or gpio source"));
                }
            }
            keys
        }
    };
    let port: u16 = take("--port").unwrap_or_else(|| "8640".into()).parse().map_err(|_| "--port")?;
    let out = PathBuf::from(take("--out").unwrap_or_else(|| ".".into()));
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
            registers: vec![(Register::Pc, if core == 0 { 0 } else { CARD_WAIT }), (Register::Pstate, 0xd3)],
        })
        .collect();
    let reset = resolved.hardware_inputs()?.ok_or("no hardware inputs")?.reset;
    let adc = reset.adc_input.as_ref().map_or(vec![], |a| a.samples.clone());
    let gpio = reset.gpio_input.as_ref().map_or(vec![], |g| g.levels.clone());
    // Configuration assets the hardware inputs name (statistics window buffers).
    let assets = xpp_common::configuration_assets(&resolved)?;
    let assembly = assemble(
        &resolved,
        &Inputs { starts: &starts, sub_cpu_registers: &[], assets: &assets, sensor_image: None },
    )?;
    let mut assembly = assembly;
    if let Some(rom) = &rom {
        xpp_common::apply_ranks(&mut assembly.execution, rom.ranks, 0x4000_0000)?;
    }
    let cpu_interface = assembly.devices["gic"]["cpu_interface"].as_u64().ok_or("GIC CPU interface missing")?;
    // --card-file CARDPATH=FILE[,..]: files on the SD card in slot 1 at power-on.
    let mut devices = assembly.devices;
    let mut backing = BTreeMap::from([(assembly.flash_asset.to_string(), flash)]);
    if let Some(list) = take("--card-file") {
        let sd = devices["nodes"]
            .as_array_mut()
            .and_then(|nodes| nodes.iter_mut().find(|node| node["name"] == "sd"))
            .ok_or("the board has no SD node")?;
        for (index, item) in list.split(',').enumerate() {
            let (card_path, local) = item.split_once('=').ok_or("--card-file takes CARDPATH=FILE")?;
            let bytes = std::fs::read(local).map_err(|e| format!("card file {local}: {e}"))?;
            let asset = format!("card-file-{index}");
            sd["model"]["files"][card_path] = serde_json::Value::String(asset.clone());
            backing.insert(asset, bytes);
        }
    }
    let spec: Spec = serde_json::from_value(devices).map_err(|e| e.to_string())?;
    let built = build(assembly.execution, spec, &backing, Mode::Strict)?;
    let mut board = built.board;
    if image.len() as u64 > CARD_WAIT {
        return Err("the start image overlaps the core 1 wait".into());
    }
    board.write_physical(0, &image)?;
    board.write_physical(CARD_WAIT, &card_wait(cpu_interface))?;
    board.set_execution_policy(ExecutionPolicy::Exact)?;
    let points = if pokes.is_empty() {
        vec![]
    } else {
        let pcs: Vec<u64> = pokes.iter().map(|&(pc, _, _)| pc).collect();
        (0..starts.len())
            .map(|core| board.instruction_points_begin(core, pcs.clone()))
            .collect::<Result<_, _>>()?
    };
    let mut console = Console {
        board,
        nodes: built.nodes,
        cores: starts.len(),
        running: true,
        failure: None,
        frame: None,
        frames: 0,
        adc: adc.iter().map(|&s| s as u16).collect(),
        gpio: gpio.iter().map(|&w| w as u16).collect(),
        releases: vec![],
        log: vec![],
        out,
        pokes,
        keys,
        points,
    };
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    println!("console on http://127.0.0.1:{port}/");
    loop {
        if console.running {
            console.run_slice();
        } else {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    if let Err(error) = serve(&mut console, stream) {
                        console.note(format!("request failed: {error}"));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error.to_string()),
            }
        }
    }
}
