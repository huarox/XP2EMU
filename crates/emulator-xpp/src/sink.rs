//! An X-Processor Pro transmit unit whose channels take data words through a
//! data register, as the X-Pro2 5.11 firmware drives the unit at 0xfff2f000.
//!
//! X-Pro2 5.11 0xb2a340..0xb2a488 address channel n of 8 at
//! 0xfff2f000 + 0x20 * n for n < 5 and 0xfff30000 + 0x20 * (n - 5) otherwise.
//! A transfer (0xb29338) clears the channel's status +0x0c, registers a
//! completion callback and programs a PL330 store into the data register
//! +0x04 (0xb2a444). The group handler (0xb28ee4, rows 0x1d and 0x1e of the
//! interrupt descriptor table 0xd7d184: interrupts 90 and 91) reads each
//! channel's status, writes bits 0 and 16 back to clear them and calls the
//! callback, with an error when bit 16 was set.
//!
//! Every store into a channel's data register, from a core or the PL330,
//! completes one transfer at the next poll: status bit 0 is set, and a
//! group's interrupt line is high while a status bit of one of its channels
//! is set. Nothing is attached: the words sent are counted and dropped, and
//! status bit 16 never reads set. The channel words other than data and
//! status, and the group words past the channels (0xb2a2c0 sets channel bits in
//! +0xa0), read back their last write; what they configure is not modeled.
use fujimod_emulator_devices::checkpoint::Checkpoint;
use fujimod_emulator_ip_arm::pl330;
use fujimod_emulator_devices::{Cx, Device};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Register window size of one channel group, in bytes.
pub const WINDOW: u64 = 0x1000;
const CHANNEL: u64 = 0x20;
const DATA: u64 = 0x04;
const STATUS: u64 = 0x0c;
const DONE: u32 = 1;

/// A channel group: its window base, its first channel, its channel count and
/// its interrupt line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Group {
    pub base: u64,
    pub first: usize,
    pub channels: usize,
    pub irq: u32,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    /// Words other than the channels' data and status, by address.
    words: BTreeMap<u64, u32>,
    status: Vec<u32>,
    /// Bytes stored into each channel's data register.
    sent: Vec<u64>,
    /// Bytes of `sent` already completed as transfers.
    completed: Vec<u64>,
    transfers: Vec<u64>,
    lines: Vec<bool>,
    poll_at: u64,
    /// Diagnostic record of the bytes stored into each data register, per
    /// transfer (bounded); not part of a checkpoint.
    #[serde(skip)]
    log: Vec<(usize, Vec<u8>)>,
    #[serde(skip)]
    pending: BTreeMap<usize, Vec<u8>>,
}

/// Transfers kept in the diagnostic record, and their total bytes.
const LOG_TRANSFERS: usize = 256;
const LOG_BYTES: usize = 8 << 20;

/// The state shared by the unit and the PL330, which stores into the data
/// registers through this window.
#[derive(Clone)]
pub struct SinkLink {
    groups: Vec<Group>,
    state: Arc<Mutex<State>>,
}
impl SinkLink {
    pub fn new(groups: Vec<Group>) -> Result<Self, String> {
        let channels: usize = groups.iter().map(|g| g.channels).sum();
        let mut next = 0;
        for group in &groups {
            if group.base & 0xfff != 0
                || group.first != next
                || group.channels == 0
                || group.channels as u64 * CHANNEL > WINDOW
                || !(32..512).contains(&group.irq)
            {
                return Err("Invalid X-Processor Pro transmit unit groups".into());
            }
            next += group.channels;
        }
        let state = State {
            status: vec![0; channels],
            sent: vec![0; channels],
            completed: vec![0; channels],
            transfers: vec![0; channels],
            lines: vec![false; groups.len()],
            ..State::default()
        };
        Ok(Self {
            groups,
            state: Arc::new(Mutex::new(state)),
        })
    }
    /// The channel and register offset of `address`.
    fn locate(&self, address: u64) -> Option<(usize, u64)> {
        self.groups.iter().find_map(|g| {
            let offset = address.checked_sub(g.base)?;
            let channel = (offset / CHANNEL) as usize;
            (channel < g.channels).then_some((g.first + channel, offset % CHANNEL))
        })
    }
    fn mapped(&self, address: u64) -> bool {
        self.groups
            .iter()
            .any(|g| address.checked_sub(g.base).is_some_and(|o| o < WINDOW))
    }
}
impl pl330::Source for SinkLink {
    fn contains(&self, address: u64, len: usize) -> bool {
        len > 0 && matches!(self.locate(address), Some((_, DATA)))
    }
    fn read(&self, _address: u64, _len: usize) -> Result<Vec<u8>, String> {
        Err("Transmit unit load from a data register".into())
    }
    fn writable(&self) -> bool {
        true
    }
    fn write(&self, address: u64, bytes: &[u8]) -> Result<(), String> {
        let Some((channel, DATA)) = self.locate(address) else {
            return Err("Transmit unit store outside a data register".into());
        };
        let mut state = self.state.lock().map_err(|_| "Transmit unit poisoned")?;
        state.sent[channel] += bytes.len() as u64;
        state.pending.entry(channel).or_default().extend_from_slice(bytes);
        Ok(())
    }
}

pub struct Sink {
    link: SinkLink,
    poll_ticks: u64,
}
impl Sink {
    /// The recorded transfers so far: (channel, bytes stored), in order.
    pub fn transfers(&self) -> Vec<(usize, Vec<u8>)> {
        self.link.state.lock().map(|s| s.log.clone()).unwrap_or_default()
    }
    pub fn new(link: &SinkLink, poll_ticks: u64) -> Result<Self, String> {
        if poll_ticks == 0 {
            return Err("Invalid X-Processor Pro transmit unit poll".into());
        }
        Ok(Self {
            link: link.clone(),
            poll_ticks,
        })
    }
    /// The mapped windows, one per group.
    pub fn windows(&self) -> Vec<(u64, u64)> {
        self.link.groups.iter().map(|g| (g.base, WINDOW)).collect()
    }
    fn update_lines(&self, state: &mut State, cx: &mut Cx<'_>) {
        for (index, group) in self.link.groups.iter().enumerate() {
            let line = state.status[group.first..group.first + group.channels]
                .iter()
                .any(|&s| s != 0);
            if line != state.lines[index] {
                state.lines[index] = line;
                cx.set_irq(group.irq, line);
            }
        }
    }
    fn check(&self, state: &State) -> Result<(), String> {
        let channels: usize = self.link.groups.iter().map(|g| g.channels).sum();
        if [
            state.status.len(),
            state.sent.len(),
            state.completed.len(),
            state.transfers.len(),
        ]
        .iter()
        .any(|&n| n != channels)
            || state.lines.len() != self.link.groups.len()
            || state.sent.iter().zip(&state.completed).any(|(s, c)| c > s)
            || state.words.iter().any(|(&a, &v)| {
                !self.link.mapped(a)
                    || a & 3 != 0
                    || v == 0
                    || matches!(self.link.locate(a), Some((_, DATA | STATUS)))
            })
        {
            return Err("Invalid transmit unit checkpoint".into());
        }
        Ok(())
    }
}
impl Device for Sink {
    fn name(&self) -> &'static str {
        "xpp-transmit-unit"
    }
    fn read(&mut self, cx: &mut Cx<'_>, address: u64, size: u8) -> u64 {
        if size != 4 || address & 3 != 0 || !self.link.mapped(address) {
            cx.unmodeled();
            return 0;
        }
        let state = self.link.state.lock().unwrap();
        u64::from(match self.link.locate(address) {
            Some((_, DATA)) => {
                drop(state);
                cx.unmodeled();
                return 0;
            }
            Some((channel, STATUS)) => state.status[channel],
            _ => state.words.get(&address).copied().unwrap_or(0),
        })
    }
    fn write(&mut self, cx: &mut Cx<'_>, address: u64, size: u8, value: u64) {
        let Ok(value) = u32::try_from(value) else {
            return cx.unmodeled();
        };
        if size != 4 || address & 3 != 0 || !self.link.mapped(address) {
            return cx.unmodeled();
        }
        let link = self.link.clone();
        let mut state = link.state.lock().unwrap();
        match self.link.locate(address) {
            Some((channel, STATUS)) => {
                state.status[channel] &= !value;
                self.update_lines(&mut state, cx);
            }
            Some((channel, DATA)) => {
                state.sent[channel] += 4;
                state.pending.entry(channel).or_default().extend_from_slice(&value.to_le_bytes());
            }
            _ if value == 0 => {
                state.words.remove(&address);
            }
            _ => {
                state.words.insert(address, value);
            }
        }
    }
    fn advance(&mut self, cx: &mut Cx<'_>) {
        let now = cx.now();
        let link = self.link.clone();
        let mut state = link.state.lock().unwrap();
        if state.poll_at > now {
            return;
        }
        state.poll_at = now + self.poll_ticks;
        for channel in 0..state.sent.len() {
            if state.sent[channel] != state.completed[channel] {
                state.completed[channel] = state.sent[channel];
                state.transfers[channel] += 1;
                state.status[channel] |= DONE;
                if let Some(bytes) = state.pending.remove(&channel) {
                    let total: usize = state.log.iter().map(|(_, b)| b.len()).sum();
                    if state.log.len() < LOG_TRANSFERS && total + bytes.len() <= LOG_BYTES {
                        state.log.push((channel, bytes));
                    }
                }
            }
        }
        self.update_lines(&mut state, cx);
    }
    fn next_deadline(&self, now: u64) -> Option<u64> {
        Some(self.link.state.lock().unwrap().poll_at.max(now))
    }
    fn save(&self) -> Value {
        serde_json::to_value(&*self.link.state.lock().unwrap()).unwrap_or(Value::Null)
    }
    fn restore(&mut self, value: &Value) -> Result<(), String> {
        let state: State = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
        self.check(&state)?;
        *self.link.state.lock().map_err(|_| "Transmit unit poisoned")? = state;
        Ok(())
    }
    fn checkpoint(&self) -> Result<Checkpoint, String> {
        let state = self.link.state.lock().map_err(|_| "Transmit unit poisoned")?;
        Checkpoint::encode(self.name(), &*state)
    }
    fn validate_checkpoint(&self, saved: &Checkpoint) -> Result<(), String> {
        if !saved.children().is_empty() || !saved.blobs().is_empty() {
            return Err(format!("{} snapshot has unexpected parts", self.name()));
        }
        let state: State = saved.decode(self.name())?;
        self.check(&state)
    }
    fn restore_checkpoint(&mut self, saved: &Checkpoint) -> Result<(), String> {
        self.validate_checkpoint(saved)?;
        let state: State = saved.decode(self.name())?;
        *self.link.state.lock().map_err(|_| "Transmit unit poisoned")? = state;
        Ok(())
    }
    fn fingerprint(&self) -> Result<Value, String> {
        Ok(self.checkpoint()?.fingerprint())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fujimod_emulator_devices::test_host::{TestHost, advance, read, write};
    use pl330::Source;

    fn groups() -> Vec<Group> {
        vec![
            Group { base: 0xfff2f000, first: 0, channels: 5, irq: 90 },
            Group { base: 0xfff30000, first: 5, channels: 3, irq: 91 },
        ]
    }

    #[test]
    fn a_stored_transfer_completes_and_holds_its_group_line_until_cleared() {
        assert!(SinkLink::new(vec![Group { base: 0xfff2f000, first: 1, channels: 5, irq: 90 }]).is_err());
        let link = SinkLink::new(groups()).unwrap();
        let mut sink = Sink::new(&link, 10).unwrap();
        let mut h = TestHost::new();
        // 0xb2a3a4 clears channel 2; 0xb2a444 names its data register for the PL330.
        write(&mut sink, &mut h, 0xfff2f04c, 0x10001);
        assert!(link.contains(0xfff2f044, 4));
        assert!(!link.contains(0xfff2f04c, 4));
        link.write(0xfff2f044, &[0; 0x114]).unwrap();
        advance(&mut sink, &mut h, 10);
        assert_eq!(read(&mut sink, &mut h, 0xfff2f04c), 1);
        assert!(sink.link.state.lock().unwrap().lines[0]);
        let saved = sink.save();
        write(&mut sink, &mut h, 0xfff2f04c, 0x10001);
        assert!(!sink.link.state.lock().unwrap().lines[0]);
        // A channel of the second group, written by a core.
        write(&mut sink, &mut h, 0xfff30024, 0x1234);
        advance(&mut sink, &mut h, 30);
        assert_eq!(read(&mut sink, &mut h, 0xfff3002c), 1);
        assert!(sink.link.state.lock().unwrap().lines[1]);
        write(&mut sink, &mut h, 0xfff30020, 7);
        assert_eq!(read(&mut sink, &mut h, 0xfff30020), 7);
        // 0xb2a2c0 sets a channel's bit in the group word +0xa0.
        write(&mut sink, &mut h, 0xfff2f0a0, 1 << 2);
        assert_eq!(read(&mut sink, &mut h, 0xfff2f0a0), 4);
        sink.restore(&saved).unwrap();
        assert_eq!(read(&mut sink, &mut h, 0xfff2f04c), 1);
        assert_eq!(read(&mut sink, &mut h, 0xfff30020), 0);
    }
}
