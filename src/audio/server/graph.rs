//! The devices of the server: the default output and input of Windows, the virtual ones of the
//! modules, the monitor of every sink, and the mixing between them. What goes only between a
//! stream and Windows stays out of it; the rest is mixed here by a clock of its own.

use super::dbus;
use super::effect::{Effect, Plugin};
use super::equalizer::Equalizer;
use super::*;
use crate::audio::aec::Canceller;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// The sink of Windows, its monitor and the source of Windows.
pub const HARDWARE: u32 = 0;
pub const HARDWARE_MONITOR: u32 = 1;
const F32: u8 = 5;

pub struct Sink {
    pub name: String,
    pub description: String,
    pub map: Vec<u8>,
    pub rate: u32,
    pub format: u8,
    pub volume: Vec<u32>,
    pub muted: bool,
    pub module: u32,
    /// Index of its monitor source.
    pub monitor: u32,
}

pub struct Source {
    pub name: String,
    pub description: String,
    pub map: Vec<u8>,
    pub rate: u32,
    pub format: u8,
    pub volume: Vec<u32>,
    pub muted: bool,
    pub module: u32,
    pub monitor_of: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum To {
    Sink(u32),
    Source(u32),
}

/// Samples carried from a source to a sink or a virtual source: what `module-loopback`,
/// the remapped and the combined devices are made of.
pub struct Link {
    pub module: u32,
    pub from: u32,
    pub to: To,
    conv: Conv,
    /// The stream of Windows it plays into, when `to` is the hardware.
    output: Option<u32>,
    /// The stream of Windows it records, when `from` is the hardware.
    input: Option<u32>,
    /// Frames that may wait.
    most: usize,
    /// A `module-loopback` shows as a stream of each side, with this index.
    pub listed: Option<u32>,
    /// Volume and mute of its sink input and of its source output.
    pub sides: [(Vec<u32>, bool); 2],
    effect: Option<Effect>,
}

impl Link {
    /// Adds what waits to `into`, at the volumes of its two streams. `blocks` has what each
    /// source carries in this stretch of time.
    fn mix(&mut self, into: &mut [f32], blocks: &BTreeMap<u32, Vec<f32>>) {
        let mut block = vec![0.0; into.len()];
        self.conv.mix(&mut block);
        if let Some(effect) = &mut self.effect {
            effect.leaving(&mut block, blocks);
        }
        for (volume, muted) in &self.sides {
            apply(&mut block, volume, *muted);
        }
        for (into, v) in into.iter_mut().zip(block) {
            *into += v;
        }
    }
}

pub struct Fifo {
    fd: u64,
    module: u32,
    device: To,
}

/// What `module-simple-protocol` does with a connection.
#[derive(Clone)]
pub struct Simple {
    pub sink: Option<u32>,
    pub source: Option<u32>,
    pub layout: Layout,
}

pub struct Module {
    pub name: String,
    pub arguments: String,
}

/// `key=value` pairs, with values that may be quoted, in all or in part, as `pa_modargs` reads
/// them: `description="My Sink"` and `properties=device.description="My Sink"` are one value.
fn arguments(text: &str) -> Vec<(String, String)> {
    let mut list = Vec::new();
    let mut rest = text.trim_start();
    while let Some((key, after)) = rest.split_once('=') {
        let mut value = String::new();
        let mut quote: Option<char> = None;
        let mut end = after.len();
        for (at, c) in after.char_indices() {
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), c) => value.push(c),
                (None, '"' | '\'') => quote = Some(c),
                (None, c) if c.is_whitespace() => {
                    end = at;
                    break;
                }
                (None, c) => value.push(c),
            }
        }
        list.push((key.trim().to_string(), value));
        rest = after[end..].trim_start();
    }
    list
}

fn value<'a>(list: &'a [(String, String)], key: &str) -> Option<&'a str> {
    list.iter().find(|a| a.0 == key).map(|a| a.1.as_str())
}

/// The names of `pa_channel_map`.
fn position(name: &str) -> Option<u8> {
    Some(match name {
        "mono" => 0,
        "front-left" | "left" => 1,
        "front-right" | "right" => 2,
        "front-center" | "center" => 3,
        "rear-center" => 4,
        "rear-left" => 5,
        "rear-right" => 6,
        "lfe" | "subwoofer" => 7,
        "front-left-of-center" => 8,
        "front-right-of-center" => 9,
        "side-left" => 10,
        "side-right" => 11,
        _ => {
            12 + name
                .strip_prefix("aux")?
                .parse::<u8>()
                .ok()
                .filter(|&n| n < 32)?
        }
    })
}

fn channel_map(text: &str) -> Option<Vec<u8>> {
    match text {
        "stereo" => Some(vec![1, 2]),
        _ => text.split(',').map(position).collect(),
    }
}

fn sample_format(name: &str) -> Option<u8> {
    Some(match name {
        "u8" => 0,
        "alaw" => 1,
        "ulaw" => 2,
        "s16le" | "s16ne" | "s16" => 3,
        "s16be" => 4,
        "float32le" | "float32ne" | "float32" => 5,
        "float32be" => 6,
        "s32le" | "s32ne" | "s32" => 7,
        "s32be" => 8,
        "s24le" | "s24ne" | "s24" => 9,
        "s24be" => 10,
        "s24-32le" | "s24-32ne" | "s24-32" => 11,
        "s24-32be" => 12,
        _ => return None,
    })
}

impl Server {
    /// The sinks and sources there are at the start.
    pub(super) fn hardware(&mut self) {
        let map = default_map(self.mix.1);
        let device = |name: &str, description: &str| Source {
            name: name.into(),
            description: description.into(),
            map: map.clone(),
            rate: self.mix.0,
            format: F32,
            volume: vec![NORMAL; map.len()],
            muted: false,
            module: INVALID,
            monitor_of: None,
        };
        let mut monitor = device(
            &format!("{SINK}.monitor"),
            "Monitor of Windows default output",
        );
        monitor.monitor_of = Some(HARDWARE);
        self.sources.insert(HARDWARE_MONITOR, monitor);
        if self.access == Access::Record {
            self.sources
                .insert(HARDWARE, device(SOURCE, "Windows default input"));
        }
        self.sinks.insert(
            HARDWARE,
            Sink {
                name: SINK.into(),
                description: "Windows default output".into(),
                map: map.clone(),
                rate: self.mix.0,
                format: F32,
                volume: vec![NORMAL; map.len()],
                muted: false,
                module: INVALID,
                monitor: HARDWARE_MONITOR,
            },
        );
        self.default_sink = HARDWARE;
        self.default_source = if self.access == Access::Record {
            HARDWARE
        } else {
            HARDWARE_MONITOR
        };
    }

    /// The sink a command names by index or by name.
    pub(super) fn find_sink(&self, index: u32, name: Option<&str>) -> Option<u32> {
        match name {
            Some("@DEFAULT_SINK@") => Some(self.default_sink),
            Some(name) => self.sinks.iter().find(|s| s.1.name == name).map(|s| *s.0),
            None if index == INVALID => Some(self.default_sink),
            None => self.sinks.contains_key(&index).then_some(index),
        }
    }

    pub(super) fn find_source(&self, index: u32, name: Option<&str>) -> Option<u32> {
        match name {
            Some("@DEFAULT_SOURCE@") => Some(self.default_source),
            Some("@DEFAULT_MONITOR@") => self.sinks.get(&self.default_sink).map(|s| s.monitor),
            Some(name) => self.sources.iter().find(|s| s.1.name == name).map(|s| *s.0),
            None if index == INVALID => Some(self.default_source),
            None => self.sources.contains_key(&index).then_some(index),
        }
    }

    /// The layout what is mixed for this source has: its channels, at the rate of the clock.
    fn bus(&self, source: u32) -> Vec<u8> {
        self.sources
            .get(&source)
            .map_or_else(|| default_map(self.mix.1), |s| s.map.clone())
    }

    /// Converter from a source to a recording stream.
    pub(super) fn conv_from(&self, source: u32, layout: &Layout) -> Conv {
        Conv::new(&self.bus(source), self.mix.0, &layout.map, layout.rate)
    }

    /// Converter from a playback stream to a sink that is mixed here.
    pub(super) fn conv_into(&self, sink: u32, layout: &Layout) -> Conv {
        let map = self
            .sinks
            .get(&sink)
            .map_or_else(|| default_map(self.mix.1), |s| s.map.clone());
        Conv::new(&layout.map, layout.rate, &map, self.mix.0)
    }

    /// Floats in the channels of the mix, from or for a stream of Windows.
    pub(super) fn windows(&self) -> Layout {
        Layout::new(F32, self.mix.1, self.mix.0, &default_map(self.mix.1)).expect("floats")
    }

    /// The channel map of a sink.
    fn bus_of_sink(&self, sink: u32) -> Vec<u8> {
        self.sinks
            .get(&sink)
            .map_or_else(|| default_map(self.mix.1), |s| s.map.clone())
    }

    fn open_host(&mut self, capture: u32) -> Option<u32> {
        let id = self.next;
        self.next += 1;
        let layout = self.windows();
        let words = [
            capture,
            layout.rate,
            layout.channels() as u32,
            layout.mask,
            layout.rate / 5,
        ];
        host(OPEN, id, &words, &[]).map(|_| id)
    }

    /// What a stream of Windows recorded, as frames of the mix.
    fn read_host(&self, id: u32) -> Vec<f32> {
        let layout = self.windows();
        let mut bytes = Vec::new();
        if let Some(samples) = host(READ, id, &[], &[]) {
            layout.to_guest(&samples, &vec![1.0; layout.channels()], &mut bytes);
        }
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect()
    }

    /// Whether the monitor of the output of Windows is wanted now.
    pub(super) fn monitoring(&self) -> bool {
        self.records
            .values()
            .any(|r| r.source == HARDWARE_MONITOR && r.direct.is_none() && !r.corked)
            || self.links.iter().any(|l| l.from == HARDWARE_MONITOR)
    }

    /// Whether the clock of the mix has to run.
    pub(super) fn mixing(&self) -> bool {
        !self.links.is_empty()
            || self.fifos.iter().any(|f| matches!(f.device, To::Source(_)))
            || self
                .playbacks
                .values()
                .any(|p| p.sink != HARDWARE && p.playing && !p.corked)
            || self
                .records
                .values()
                .any(|r| r.conv.is_some() && r.direct.is_none() && !r.corked)
    }

    fn add_link(&mut self, module: u32, from: u32, to: To, relabel: Option<Vec<u8>>) -> Option<()> {
        let from_map = relabel.unwrap_or_else(|| self.bus(from));
        let to_map = match to {
            To::Sink(s) => self.sinks.get(&s)?.map.clone(),
            To::Source(s) => self.bus(s),
        };
        let input = if from == HARDWARE {
            Some(self.open_host(CAPTURE)?)
        } else {
            None
        };
        self.links.push(Link {
            module,
            from,
            to,
            conv: Conv::new(&from_map, self.mix.0, &to_map, self.mix.0),
            output: None,
            input,
            most: self.mix.0 as usize / 5,
            listed: None,
            sides: Default::default(),
            effect: None,
        });
        Some(())
    }

    fn listed(&self, id: u32) -> Option<usize> {
        self.links.iter().position(|l| l.listed == Some(id))
    }

    /// The streams of the loopbacks.
    pub(super) fn loopbacks(&self) -> Vec<u32> {
        self.links.iter().filter_map(|l| l.listed).collect()
    }

    /// Whether `id` is a stream of a loopback.
    pub(super) fn is_loopback(&self, id: u32) -> bool {
        self.listed(id).is_some()
    }

    /// The sink input (`output` false) or the source output of a loopback.
    pub(super) fn loopback_stream(&self, w: &mut Writer, id: u32, output: bool, version: u32) {
        let Some(l) = self.listed(id).map(|k| &self.links[k]) else {
            return;
        };
        let (device, map) = match (output, l.to) {
            (true, _) => (l.from, self.bus(l.from)),
            (false, To::Sink(s) | To::Source(s)) => (s, self.bus_of_sink(s)),
        };
        let (volume, muted) = &l.sides[usize::from(output)];
        let volume = if volume.is_empty() {
            vec![NORMAL; map.len()]
        } else {
            volume.clone()
        };
        let name = if output {
            "Loopback to sink"
        } else {
            "Loopback from source"
        };
        w.u32(id)
            .string(name)
            .u32(l.module)
            .u32(INVALID)
            .u32(device);
        w.sample_spec(F32, map.len() as u8, self.mix.0);
        w.channel_map(&map);
        if !output {
            w.cvolume(&volume);
        }
        w.usec(0).usec(10_000).string("Windows").string("elfo");
        if !output {
            w.bool(*muted);
        }
        if version >= 13 {
            w.proplist(&[("media.name".to_string(), name.as_bytes().to_vec())]);
        }
        if version >= 19 {
            w.bool(false);
        }
        if !output {
            if version >= 20 {
                w.bool(true).bool(true);
            }
            if version >= 21 {
                w.pcm_format();
            }
        } else if version >= 22 {
            w.cvolume(&volume).bool(*muted).bool(true).bool(true);
            w.pcm_format();
        }
    }

    pub(super) fn set_loopback(
        &mut self,
        id: u32,
        output: bool,
        volume: Option<Vec<u32>>,
        muted: Option<bool>,
    ) {
        let Some(k) = self.listed(id) else {
            return;
        };
        let side = &mut self.links[k].sides[usize::from(output)];
        if let Some(volume) = volume {
            side.0 = volume;
        }
        if let Some(muted) = muted {
            side.1 = muted;
        }
    }

    /// Unloads the module of a loopback, as killing one of its streams does.
    pub(super) fn kill_loopback(&mut self, id: u32) {
        if let Some(k) = self.listed(id) {
            let module = self.links[k].module;
            self.unload(module);
        }
    }

    /// Moves one end of a loopback to another device.
    pub(super) fn move_loopback(&mut self, id: u32, output: bool, device: u32) -> bool {
        let Some(k) = self.listed(id) else {
            return false;
        };
        let old = self.links.remove(k);
        for stream in [old.input, old.output].into_iter().flatten() {
            host(CLOSE, stream, &[], &[]);
        }
        let (from, to) = if output {
            (device, old.to)
        } else {
            (old.from, To::Sink(device))
        };
        if self.add_link(old.module, from, to, None).is_none() {
            return false;
        }
        if let Some(link) = self.links.last_mut() {
            link.conv
                .silence(old.most.saturating_sub(self.mix.0 as usize / 10));
            link.most = old.most;
            link.listed = old.listed;
            link.sides = old.sides;
        }
        true
    }

    /// Runs the clock of the mix up to now.
    pub(super) fn mix_up_to_now(&mut self) {
        if !self.monitoring()
            && let Some(id) = self.loopback.take()
        {
            host(CLOSE, id.0, &[], &[]);
        }
        if !self.mixing() {
            self.clock = None;
            return;
        }
        let rate = f64::from(self.mix.0);
        let now = Instant::now();
        let last = *self.clock.get_or_insert(now - Duration::from_millis(10));
        let mut n = ((now - last).as_secs_f64() * rate) as usize;
        if n == 0 {
            return;
        }
        self.clock = Some(last + Duration::from_secs_f64(n as f64 / rate));
        if n > self.mix.0 as usize / 5 {
            n = self.mix.0 as usize / 5;
            self.clock = Some(now);
        }

        for k in 0..self.links.len() {
            if let Some(id) = self.links[k].input {
                let samples = self.read_host(id);
                let link = &mut self.links[k];
                link.conv.push(&samples);
                link.conv.limit(link.most);
            }
        }

        // What each source other than the microphone has for this stretch of time.
        let mut blocks: BTreeMap<u32, Vec<f32>> = BTreeMap::new();
        for (&index, sink) in &self.sinks {
            if index == HARDWARE {
                continue;
            }
            let mut block = vec![0.0; n * sink.map.len()];
            for (&id, p) in self.playbacks.iter_mut().filter(|p| p.1.sink == index) {
                let taken = p.feed(n, &mut block);
                direct(&mut self.records, &mut self.clients, id, &taken);
            }
            for link in self.links.iter_mut().filter(|l| l.to == To::Sink(index)) {
                link.mix(&mut block, &blocks);
            }
            apply(&mut block, &sink.volume, sink.muted);
            blocks.insert(sink.monitor, block);
        }
        for (&index, source) in &self.sources {
            if index == HARDWARE || source.monitor_of.is_some() {
                continue;
            }
            let mut block = vec![0.0; n * source.map.len()];
            for link in self.links.iter_mut().filter(|l| l.to == To::Source(index)) {
                link.mix(&mut block, &blocks);
            }
            blocks.insert(index, block);
        }
        for f in &self.fifos {
            match f.device {
                To::Source(source) => {
                    let (Some(s), Some(block)) =
                        (self.sources.get(&source), blocks.get_mut(&source))
                    else {
                        continue;
                    };
                    let width = pcm::size(s.format).unwrap_or(2);
                    let mut bytes = vec![0; n * s.map.len() * width];
                    let got = files::read(f.fd, &mut bytes).max(0) as usize;
                    for (v, b) in block.iter_mut().zip(bytes[..got].chunks_exact(width)) {
                        *v += pcm::decode(s.format, b);
                    }
                }
                To::Sink(sink) => {
                    let Some(s) = self.sinks.get(&sink) else {
                        continue;
                    };
                    if let Some(block) = blocks.get(&s.monitor) {
                        let mut bytes = Vec::new();
                        for &v in block {
                            pcm::encode(s.format, v, &mut bytes);
                        }
                        // A full pipe drops them.
                        files::write(f.fd, &bytes);
                    }
                }
            }
        }
        let monitoring = self.monitoring();
        let mut monitor = vec![0.0; n * usize::from(self.mix.1)];
        self.play_links(n, &mut monitor, &blocks);
        if monitoring {
            if self.access == Access::Record {
                // All that Windows plays, as the monitor of a Linux host.
                if self.loopback.is_none()
                    && let Some(id) = self.open_host(CAPTURE | LOOPBACK)
                {
                    let layout = self.windows();
                    let conv = Conv::new(&layout.map, layout.rate, &layout.map, layout.rate);
                    self.loopback = Some((id, conv));
                }
                monitor.fill(0.0);
                if let Some((id, _)) = self.loopback {
                    let samples = self.read_host(id);
                    if let Some((_, conv)) = &mut self.loopback {
                        conv.push(&samples);
                        conv.limit(self.mix.0 as usize / 10);
                        conv.mix(&mut monitor);
                    }
                }
            } else {
                // Without the right to record: only what this container plays.
                for tap in self.playbacks.values_mut().filter_map(|p| p.tap.as_mut()) {
                    tap.mix(&mut monitor);
                }
            }
            blocks.insert(HARDWARE_MONITOR, monitor);
        }
        for (index, source) in &self.sources {
            if let Some(block) = blocks.get_mut(index) {
                apply(block, &source.volume, source.muted);
            }
        }

        for link in &mut self.links {
            if let Some(block) = blocks.get(&link.from) {
                match link.effect.as_mut().and_then(|e| e.entering(block)) {
                    Some(changed) => link.conv.push(&changed),
                    None => link.conv.push(block),
                }
                link.conv.limit(link.most.max(n * 2));
            }
        }
        for (&id, r) in &mut self.records {
            let Some(client) = self.clients[r.client].as_mut() else {
                continue;
            };
            let (false, None, Some(block)) = (r.corked, r.direct, blocks.get(&r.source)) else {
                continue;
            };
            r.take(block);
            r.send(id, client);
        }
    }

    /// Plays what the links carry to the output of Windows, and adds it to its monitor.
    fn play_links(&mut self, n: usize, monitor: &mut [f32], blocks: &BTreeMap<u32, Vec<f32>>) {
        let layout = self.windows();
        let Some(sink) = self.sinks.get(&HARDWARE) else {
            return;
        };
        let gains = layout.gains(&sink.volume, &[NORMAL], sink.muted);
        for k in 0..self.links.len() {
            if self.links[k].to != To::Sink(HARDWARE) {
                continue;
            }
            let mut block = vec![0.0; n * layout.channels()];
            self.links[k].mix(&mut block, blocks);
            for (m, v) in monitor.iter_mut().zip(&block) {
                *m += v;
            }
            // Silence needs no stream.
            if self.links[k].output.is_none() {
                if block.iter().all(|&v| v == 0.0) {
                    continue;
                }
                self.links[k].output = self.open_host(0);
            }
            let Some(id) = self.links[k].output else {
                continue;
            };
            let bytes: Vec<u8> = block.iter().flat_map(|v| v.to_le_bytes()).collect();
            host(WRITE, id, &[], &layout.to_windows(&bytes, &gains));
        }
    }

    /// A new sink with its monitor; `None` if the name is taken.
    fn add_sink(
        &mut self,
        module: u32,
        args: &[(String, String)],
        key: &str,
        name: &str,
        map: Vec<u8>,
    ) -> Result<u32, u32> {
        let name = self.name_for(args, key, name, |s, n| {
            s.sinks.values().any(|d| d.name == n)
        })?;
        let properties = arguments(value(args, "sink_properties").unwrap_or_default());
        let description = value(&properties, "device.description")
            .unwrap_or(&name)
            .to_string();
        let format = value(args, "format").map_or(Some(F32), sample_format);
        let rate = value(args, "rate").map_or(Ok(self.mix.0), str::parse);
        let (Some(format), Ok(rate @ 1..=768_000)) = (format, rate) else {
            return Err(INVALID_ARGUMENT);
        };
        let (index, monitor) = (self.next_sink, self.next_source);
        self.next_sink += 1;
        self.next_source += 1;
        let volume = vec![NORMAL; map.len()];
        self.sources.insert(
            monitor,
            Source {
                name: format!("{name}.monitor"),
                description: format!("Monitor of {description}"),
                map: map.clone(),
                rate,
                format,
                volume: volume.clone(),
                muted: false,
                module,
                monitor_of: Some(index),
            },
        );
        self.sinks.insert(
            index,
            Sink {
                name,
                description,
                map,
                rate,
                format,
                volume,
                muted: false,
                module,
                monitor,
            },
        );
        self.event(ON_SINK, NEW, index);
        self.event(ON_SOURCE, NEW, monitor);
        Ok(index)
    }

    fn add_source(
        &mut self,
        module: u32,
        args: &[(String, String)],
        name: &str,
        map: Vec<u8>,
    ) -> Result<u32, u32> {
        let name = self.name_for(args, "source_name", name, |s, n| {
            s.sources.values().any(|d| d.name == n)
        })?;
        let properties = arguments(value(args, "source_properties").unwrap_or_default());
        let description = value(&properties, "device.description")
            .unwrap_or(&name)
            .to_string();
        let format = value(args, "format").map_or(Some(F32), sample_format);
        let rate = value(args, "rate").map_or(Ok(self.mix.0), str::parse);
        let (Some(format), Ok(rate @ 1..=768_000)) = (format, rate) else {
            return Err(INVALID_ARGUMENT);
        };
        let index = self.next_source;
        self.next_source += 1;
        self.sources.insert(
            index,
            Source {
                name,
                description,
                volume: vec![NORMAL; map.len()],
                map,
                rate,
                format,
                muted: false,
                module,
                monitor_of: None,
            },
        );
        self.event(ON_SOURCE, NEW, index);
        Ok(index)
    }

    /// The name asked for, which must be free, or the default one with a number if it is not.
    fn name_for(
        &self,
        args: &[(String, String)],
        key: &str,
        default: &str,
        taken: impl Fn(&Server, &str) -> bool,
    ) -> Result<String, u32> {
        if let Some(name) = value(args, key) {
            return if taken(self, name) {
                Err(MODULE_FAILED)
            } else {
                Ok(name.to_string())
            };
        }
        let mut name = default.to_string();
        let mut n = 1;
        while taken(self, &name) {
            n += 1;
            name = format!("{default}.{n}");
        }
        Ok(name)
    }

    /// The channels the arguments ask for, or `otherwise`.
    fn map_of(args: &[(String, String)], otherwise: Vec<u8>) -> Result<Vec<u8>, u32> {
        if let Some(text) = value(args, "channel_map") {
            return channel_map(text).ok_or(INVALID_ARGUMENT);
        }
        match value(args, "channels") {
            None => Ok(otherwise),
            Some(n) => match n.parse() {
                Ok(n @ 1..=32) => Ok(default_map(n)),
                _ => Err(INVALID_ARGUMENT),
            },
        }
    }

    /// `pactl load-module`: the index of the module.
    pub(super) fn load(&mut self, name: &str, text: &str) -> Result<u32, u32> {
        let index = self.next_module;
        self.modules.insert(
            index,
            Module {
                name: name.to_string(),
                arguments: text.to_string(),
            },
        );
        match self.build(index, name, &arguments(text)) {
            Ok(()) => {
                self.next_module += 1;
                self.event(ON_MODULE, NEW, index);
                Ok(index)
            }
            Err(e) => {
                self.unload(index);
                Err(e)
            }
        }
    }

    fn build(&mut self, module: u32, name: &str, args: &[(String, String)]) -> Result<(), u32> {
        let stereo = default_map(self.mix.1);
        let relabel = value(args, "master_channel_map").and_then(channel_map);
        match name {
            "module-null-sink" => {
                let map = Self::map_of(args, stereo)?;
                self.add_sink(module, args, "sink_name", "null", map)?;
            }
            "module-remap-sink" | "module-virtual-sink" => {
                let master = self
                    .find_sink(INVALID, value(args, "master"))
                    .ok_or(MODULE_FAILED)?;
                let m = &self.sinks[&master];
                let default = format!("{}.remapped", m.name);
                let map = Self::map_of(args, m.map.clone())?;
                let sink = self.add_sink(module, args, "sink_name", &default, map)?;
                let monitor = self.sinks[&sink].monitor;
                self.add_link(module, monitor, To::Sink(master), relabel)
                    .ok_or(MODULE_FAILED)?;
            }
            "module-combine-sink" | "module-combine" => {
                let slaves: Vec<u32> = match value(args, "slaves") {
                    Some(list) => list
                        .split(',')
                        .map(|n| self.find_sink(INVALID, Some(n)).ok_or(MODULE_FAILED))
                        .collect::<Result<_, _>>()?,
                    None => vec![HARDWARE],
                };
                let map = Self::map_of(args, stereo)?;
                let sink = self.add_sink(module, args, "sink_name", "combined", map)?;
                let monitor = self.sinks[&sink].monitor;
                for slave in slaves {
                    self.add_link(module, monitor, To::Sink(slave), None)
                        .ok_or(MODULE_FAILED)?;
                }
            }
            "module-null-source" => {
                let map = Self::map_of(args, stereo)?;
                self.add_source(module, args, "source.null", map)?;
            }
            "module-remap-source" | "module-virtual-source" => {
                let master = self
                    .find_source(INVALID, value(args, "master"))
                    .filter(|s| self.sources.contains_key(s))
                    .ok_or(MODULE_FAILED)?;
                let m = &self.sources[&master];
                let default = format!("{}.remapped", m.name);
                let map = Self::map_of(args, m.map.clone())?;
                let source = self.add_source(module, args, &default, map)?;
                self.add_link(module, master, To::Source(source), relabel)
                    .ok_or(MODULE_FAILED)?;
            }
            "module-loopback" => {
                let source = self
                    .find_source(INVALID, value(args, "source"))
                    .filter(|s| self.sources.contains_key(s))
                    .ok_or(MODULE_FAILED)?;
                let sink = self
                    .find_sink(INVALID, value(args, "sink"))
                    .ok_or(MODULE_FAILED)?;
                let latency: u32 = value(args, "latency_msec")
                    .map_or(Ok(200), str::parse)
                    .ok()
                    .filter(|ms| (1..=30_000).contains(ms))
                    .ok_or(INVALID_ARGUMENT)?;
                self.add_link(module, source, To::Sink(sink), None)
                    .ok_or(MODULE_FAILED)?;
                let frames = (u64::from(self.mix.0) * u64::from(latency) / 1000) as usize;
                if let Some(link) = self.links.last_mut() {
                    link.conv.silence(frames);
                    link.most = frames + self.mix.0 as usize / 10;
                    link.listed = Some(self.next);
                    self.next += 1;
                }
            }
            "module-pipe-sink" | "module-pipe-source" => self.build_pipe(module, name, args)?,
            "module-native-protocol-unix" => {
                let path = value(args, "socket").unwrap_or("/tmp/pulse/native");
                let fd = listen(path).map_err(|_| MODULE_FAILED)?;
                self.listeners.push((fd, module));
            }
            "module-native-protocol-tcp" => {
                let port = value(args, "port")
                    .map_or(Ok(4713), str::parse)
                    .map_err(|_| INVALID_ARGUMENT)?;
                let address = value(args, "listen")
                    .map_or(Ok(std::net::Ipv4Addr::UNSPECIFIED), str::parse)
                    .map_err(|_| INVALID_ARGUMENT)?;
                let fd = listen_tcp(address, port).map_err(|_| MODULE_FAILED)?;
                self.listeners.push((fd, module));
            }
            "module-echo-cancel" => self.build_echo_cancel(module, args)?,
            "module-ladspa-sink" | "module-equalizer-sink" => {
                self.build_filter_sink(module, name, args)?
            }
            "module-dbus-protocol" => self.build_dbus(module, args)?,
            "module-simple-protocol-unix" | "module-simple-protocol-tcp" => {
                self.build_simple(module, name, args)?
            }
            // What these arrange, the server does by itself.
            "module-always-sink"
            | "module-always-source"
            | "module-augment-properties"
            | "module-card-restore"
            | "module-default-device-restore"
            | "module-device-restore"
            | "module-filter-apply"
            | "module-filter-heuristics"
            | "module-intended-roles"
            | "module-rescue-streams"
            | "module-role-cork"
            | "module-stream-restore"
            | "module-suspend-on-idle"
            | "module-switch-on-connect"
            | "module-switch-on-port-available" => {}
            _ => return Err(MODULE_FAILED),
        }
        Ok(())
    }

    fn build_dbus(&mut self, module: u32, args: &[(String, String)]) -> Result<(), u32> {
        let access = value(args, "access").unwrap_or("local");
        if !matches!(access, "local" | "remote" | "local,remote" | "remote,local") {
            return Err(INVALID_ARGUMENT);
        }
        if access.contains("local") {
            let fd = listen(dbus::SOCKET).map_err(|_| MODULE_FAILED)?;
            self.listeners.push((fd, module));
        }
        if access.contains("remote") {
            let port = value(args, "tcp_port")
                .map_or(Ok(24883), str::parse)
                .map_err(|_| INVALID_ARGUMENT)?;
            let address = value(args, "tcp_listen")
                .map_or(Ok(std::net::Ipv4Addr::UNSPECIFIED), str::parse)
                .map_err(|_| INVALID_ARGUMENT)?;
            let fd = listen_tcp(address, port).map_err(|_| MODULE_FAILED)?;
            self.listeners.push((fd, module));
        }
        self.dbus_modules.push(module);
        self.join_session_bus();
        Ok(())
    }

    /// The filter of an equalizer sink, on the link that leaves it.
    pub(super) fn equalizer(&self, sink: u32) -> Option<&Equalizer> {
        let monitor = self.sinks.get(&sink)?.monitor;
        self.links
            .iter()
            .filter(|l| l.from == monitor)
            .find_map(|l| match &l.effect {
                Some(Effect::Equalizer(e)) => Some(&**e),
                _ => None,
            })
    }

    pub(super) fn equalizer_mut(&mut self, sink: u32) -> Option<&mut Equalizer> {
        let monitor = self.sinks.get(&sink)?.monitor;
        self.links
            .iter_mut()
            .filter(|l| l.from == monitor)
            .find_map(|l| match &mut l.effect {
                Some(Effect::Equalizer(e)) => Some(&mut **e),
                _ => None,
            })
    }

    /// A sink whose sound goes to the echo canceller's master sink, and a source with what the
    /// master source hears, less that.
    fn build_echo_cancel(&mut self, module: u32, args: &[(String, String)]) -> Result<(), u32> {
        let sink_master = self
            .find_sink(INVALID, value(args, "sink_master"))
            .ok_or(MODULE_FAILED)?;
        let source_master = self
            .find_source(INVALID, value(args, "source_master"))
            .filter(|s| self.sources.contains_key(s))
            .ok_or(MODULE_FAILED)?;
        let m = &self.sinks[&sink_master];
        let default = format!("{}.echo-cancel", m.name);
        let map = Self::map_of(args, m.map.clone())?;
        let sink = self.add_sink(module, args, "sink_name", &default, map.clone())?;
        let reference = self.sinks[&sink].monitor;
        self.add_link(module, reference, To::Sink(sink_master), None)
            .ok_or(MODULE_FAILED)?;
        let default = format!("{}.echo-cancel", self.sources[&source_master].name);
        let channels = map.len();
        let source = self.add_source(module, args, &default, map)?;
        self.add_link(module, source_master, To::Source(source), None)
            .ok_or(MODULE_FAILED)?;
        if let Some(link) = self.links.last_mut() {
            link.effect = Some(Effect::Cancel {
                canceller: Box::new(Canceller::new(channels)),
                reference,
            });
        }
        Ok(())
    }

    /// `module-ladspa-sink` and `module-equalizer-sink`: a sink that changes what it gets and
    /// plays it into its master.
    fn build_filter_sink(
        &mut self,
        module: u32,
        name: &str,
        args: &[(String, String)],
    ) -> Result<(), u32> {
        let master = value(args, "sink_master").or_else(|| value(args, "master"));
        let master = self.find_sink(INVALID, master).ok_or(MODULE_FAILED)?;
        let m = &self.sinks[&master];
        let ladspa = name == "module-ladspa-sink";
        let kind = if ladspa { "ladspa" } else { "equalizer" };
        let default = format!("{}.{kind}", m.name);
        let map = Self::map_of(args, m.map.clone())?;
        let effect = if ladspa {
            let (Some(plugin), Some(label)) = (value(args, "plugin"), value(args, "label")) else {
                return Err(INVALID_ARGUMENT);
            };
            let rest = ["control", "input_ladspaport_map", "output_ladspaport_map"]
                .map(|key| value(args, key).unwrap_or_default());
            let plugin =
                Plugin::start(plugin, label, self.mix.0, map.len(), rest).ok_or(MODULE_FAILED)?;
            Some(Effect::Plugin(plugin))
        } else {
            Some(Effect::Equalizer(Box::new(Equalizer::new(
                map.len(),
                self.mix.0,
            ))))
        };
        let sink = self.add_sink(module, args, "sink_name", &default, map)?;
        let monitor = self.sinks[&sink].monitor;
        self.add_link(module, monitor, To::Sink(master), None)
            .ok_or(MODULE_FAILED)?;
        if let Some(link) = self.links.last_mut() {
            link.effect = effect;
        }
        if !ladspa {
            self.equalizer_signal("SinkAdded", sink);
        }
        Ok(())
    }

    /// Raw samples over a socket: what comes in is played, what a source hears goes out.
    fn build_simple(
        &mut self,
        module: u32,
        name: &str,
        args: &[(String, String)],
    ) -> Result<(), u32> {
        let flag = |key: &str, default: bool| match value(args, key) {
            None => Ok(default),
            Some("1" | "yes" | "true" | "on") => Ok(true),
            Some("0" | "no" | "false" | "off") => Ok(false),
            Some(_) => Err(INVALID_ARGUMENT),
        };
        let sink = if flag("playback", true)? {
            let sink = self.find_sink(INVALID, value(args, "sink"));
            Some(sink.ok_or(MODULE_FAILED)?)
        } else {
            None
        };
        let source = if flag("record", false)? {
            let source = self.find_source(INVALID, value(args, "source"));
            Some(source.ok_or(MODULE_FAILED)?)
        } else {
            None
        };
        let format = value(args, "format").map_or(Some(3), sample_format);
        let rate = value(args, "rate").map_or(Ok(44_100), str::parse);
        let map = Self::map_of(args, default_map(2))?;
        let layout = match (format, rate) {
            (Some(format), Ok(rate)) => Layout::new(format, map.len() as u8, rate, &map),
            _ => None,
        }
        .ok_or(INVALID_ARGUMENT)?;
        let fd = if name == "module-simple-protocol-unix" {
            listen(value(args, "socket").unwrap_or("/tmp/pulse/simple"))
        } else {
            let port = value(args, "port")
                .map_or(Ok(4712), str::parse)
                .map_err(|_| INVALID_ARGUMENT)?;
            let address = value(args, "listen")
                .map_or(Ok(std::net::Ipv4Addr::UNSPECIFIED), str::parse)
                .map_err(|_| INVALID_ARGUMENT)?;
            listen_tcp(address, port)
        }
        .map_err(|_| MODULE_FAILED)?;
        self.listeners.push((fd, module));
        self.simple.insert(
            module,
            Simple {
                sink,
                source,
                layout,
            },
        );
        Ok(())
    }

    fn build_pipe(
        &mut self,
        module: u32,
        name: &str,
        args: &[(String, String)],
    ) -> Result<(), u32> {
        let sink = name == "module-pipe-sink";
        let mut args = args.to_vec();
        for (key, default) in [("format", "s16le"), ("rate", "44100"), ("channels", "2")] {
            if value(&args, key).is_none() {
                args.push((key.into(), default.into()));
            }
        }
        let map = Self::map_of(&args, default_map(2))?;
        let default = if sink {
            "/tmp/music.output"
        } else {
            "/tmp/music.input"
        };
        let path = value(&args, "file").unwrap_or(default).to_string();
        let _ = files::ops::mknod(AT_FDCWD, &path, 0o010000 | 0o666);
        // Both ways, so that opening waits for nobody.
        let fd = files::open_at(AT_FDCWD, &path, 2 | SOCK_NONBLOCK, 0);
        let fd = u64::try_from(fd).map_err(|_| MODULE_FAILED)?;
        let added = if sink {
            self.add_sink(module, &args, "sink_name", "fifo_output", map)
                .map(To::Sink)
        } else {
            self.add_source(module, &args, "fifo_input", map)
                .map(To::Source)
        };
        match added {
            Ok(device) => {
                self.fifos.push(Fifo { fd, module, device });
                Ok(())
            }
            Err(e) => {
                files::close(fd);
                Err(e)
            }
        }
    }

    /// `pactl unload-module`: takes away what it made; streams go to the default devices.
    pub(super) fn unload(&mut self, module: u32) -> bool {
        let existed = self.modules.remove(&module).is_some();
        let sinks: Vec<u32> = self
            .sinks
            .iter()
            .filter(|s| s.1.module == module)
            .map(|s| *s.0)
            .collect();
        let sources: Vec<u32> = self
            .sources
            .iter()
            .filter(|s| s.1.module == module)
            .map(|s| *s.0)
            .collect();
        let gone = |l: &Link| {
            l.module == module
                || sources.contains(&l.from)
                || match l.to {
                    To::Sink(s) => sinks.contains(&s),
                    To::Source(s) => sources.contains(&s),
                }
        };
        // The equalizer is a link: it is looked for before the links go.
        let equalized: Vec<u32> = sinks
            .iter()
            .copied()
            .filter(|&s| self.equalizer(s).is_some())
            .collect();
        let mut others = Vec::new();
        let mut k = 0;
        while k < self.links.len() {
            if gone(&self.links[k]) {
                let link = self.links.remove(k);
                for id in [link.input, link.output].into_iter().flatten() {
                    host(CLOSE, id, &[], &[]);
                }
                if link.module != module {
                    others.push(link.module);
                }
            } else {
                k += 1;
            }
        }
        for f in self.fifos.iter().filter(|f| f.module == module) {
            files::close(f.fd);
        }
        self.fifos.retain(|f| f.module != module);
        for &(fd, _) in self.listeners.iter().filter(|l| l.1 == module) {
            files::close(fd);
        }
        self.listeners.retain(|l| l.1 != module);
        self.simple.remove(&module);
        if self.dbus_modules.contains(&module) {
            self.dbus_modules.retain(|&m| m != module);
            for peer in self.peers.drain(..) {
                files::close(peer.fd);
            }
        }
        for index in equalized {
            self.equalizer_signal("SinkRemoved", index);
        }
        for &index in &sinks {
            self.sinks.remove(&index);
            self.event(ON_SINK, REMOVE, index);
        }
        for &index in &sources {
            self.sources.remove(&index);
            self.event(ON_SOURCE, REMOVE, index);
        }
        if sinks.contains(&self.default_sink) {
            self.default_sink = HARDWARE;
        }
        if sources.contains(&self.default_source) {
            self.default_source = if self.access == Access::Record {
                HARDWARE
            } else {
                HARDWARE_MONITOR
            };
        }
        let moved: Vec<u32> = self
            .playbacks
            .iter()
            .filter(|p| sinks.contains(&p.1.sink))
            .map(|p| *p.0)
            .collect();
        for id in moved {
            self.move_playback(id, self.default_sink);
        }
        let moved: Vec<u32> = self
            .records
            .iter()
            .filter(|r| sources.contains(&r.1.source))
            .map(|r| *r.0)
            .collect();
        for id in moved {
            self.move_record(id, self.default_source);
        }
        if existed {
            self.event(ON_MODULE, REMOVE, module);
        }
        // What lost a device it depends on goes with it.
        for other in others {
            self.unload(other);
        }
        existed
    }

    /// A sink, as `pa_sink_info` has it.
    pub(super) fn sink_info(&self, w: &mut Writer, index: u32, version: u32) {
        let Some(s) = self.sinks.get(&index) else {
            return;
        };
        w.u32(index).string(&s.name).string(&s.description);
        w.sample_spec(s.format, s.map.len() as u8, s.rate);
        w.channel_map(&s.map);
        w.u32(s.module).cvolume(&s.volume).bool(s.muted);
        w.u32(s.monitor);
        match self.sources.get(&s.monitor) {
            Some(m) => w.string(&m.name),
            None => w.null(),
        };
        // Latency, driver, flags.
        w.usec(0).string("elfo").u32(0);
        if version >= 13 {
            w.proplist(&[(
                "device.description".to_string(),
                s.description.clone().into_bytes(),
            )]);
            w.usec(10_000);
        }
        if version >= 15 {
            let idle = self.playbacks.values().all(|p| p.sink != index);
            w.volume(NORMAL)
                .u32(u32::from(idle))
                .u32(NORMAL + 1)
                .u32(INVALID);
        }
        if version >= 16 {
            w.u32(0).null();
        }
        if version >= 21 {
            w.u8(1).pcm_format();
        }
    }

    /// A source, as `pa_source_info` has it.
    pub(super) fn source_info(&self, w: &mut Writer, index: u32, version: u32) {
        let Some(s) = self.sources.get(&index) else {
            return;
        };
        w.u32(index).string(&s.name).string(&s.description);
        w.sample_spec(s.format, s.map.len() as u8, s.rate);
        w.channel_map(&s.map);
        w.u32(s.module).cvolume(&s.volume).bool(s.muted);
        match s.monitor_of.and_then(|i| Some((i, self.sinks.get(&i)?))) {
            Some((i, sink)) => w.u32(i).string(&sink.name),
            None => w.u32(INVALID).null(),
        };
        w.usec(0).string("elfo").u32(0);
        if version >= 13 {
            w.proplist(&[(
                "device.description".to_string(),
                s.description.clone().into_bytes(),
            )]);
            w.usec(10_000);
        }
        if version >= 15 {
            let idle = self.records.values().all(|r| r.source != index);
            w.volume(NORMAL)
                .u32(u32::from(idle))
                .u32(NORMAL + 1)
                .u32(INVALID);
        }
        if version >= 16 {
            w.u32(0).null();
        }
        if version >= 22 {
            w.u8(1).pcm_format();
        }
    }

    pub(super) fn module_info(&self, w: &mut Writer, index: u32, version: u32) {
        let Some(m) = self.modules.get(&index) else {
            return;
        };
        w.u32(index).string(&m.name);
        match m.arguments.is_empty() {
            true => w.null(),
            false => w.string(&m.arguments),
        };
        w.u32(INVALID);
        if version < 15 {
            w.bool(false);
        } else {
            w.proplist(&[]);
        }
    }
}

/// The volume of a device mixed here.
fn apply(block: &mut [f32], volume: &[u32], muted: bool) {
    for (k, v) in block.iter_mut().enumerate() {
        let level = volume
            .get(k % volume.len().max(1))
            .copied()
            .unwrap_or(NORMAL);
        *v *= if muted {
            0.0
        } else {
            (f64::from(level) / f64::from(NORMAL)).powi(3) as f32
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_arguments_are_split_as_pulseaudio_does() {
        let list =
            arguments("sink_name=a sink_properties=\"device.description='My sink'\" rate=8000");
        assert_eq!(value(&list, "sink_name"), Some("a"));
        assert_eq!(value(&list, "rate"), Some("8000"));
        let properties = arguments(value(&list, "sink_properties").expect("there"));
        assert_eq!(value(&properties, "device.description"), Some("My sink"));
    }

    #[test]
    fn a_quote_may_open_in_the_middle_of_a_value() {
        let list =
            arguments("sink_name=a sink_properties=device.description=\"My Sink\" rate=8000");
        assert_eq!(
            value(&list, "sink_properties"),
            Some("device.description=My Sink")
        );
        assert_eq!(value(&list, "rate"), Some("8000"));
    }
}
