//! What some modules do to the samples they carry: `module-echo-cancel` and
//! `module-ladspa-sink`, whose plugin is Linux code and runs in a program of the container.

use super::equalizer::Equalizer;
use super::*;
use crate::audio::aec::Canceller;
use std::collections::BTreeMap;

pub enum Effect {
    /// Takes the echo of the monitor source `reference` away from the microphone; on the way out
    /// of the link.
    Cancel {
        canceller: Box<Canceller>,
        reference: u32,
    },
    /// On the way into the link.
    Plugin(Plugin),
    /// On the way into the link.
    Equalizer(Box<Equalizer>),
}

impl Effect {
    pub fn entering(&mut self, block: &[f32]) -> Option<Vec<f32>> {
        match self {
            Effect::Plugin(p) => Some(p.process(block)),
            Effect::Equalizer(e) => Some(e.process(block)),
            Effect::Cancel { .. } => None,
        }
    }

    /// `blocks` has what each source carries in this stretch of time.
    pub fn leaving(&mut self, samples: &mut [f32], blocks: &BTreeMap<u32, Vec<f32>>) {
        let Effect::Cancel {
            canceller,
            reference,
        } = self
        else {
            return;
        };
        let frames = samples.len() / canceller.channels();
        let mut mono = vec![0.0; frames];
        if let Some(block) = blocks.get(reference)
            && frames > 0
        {
            let channels = (block.len() / frames).max(1);
            for (m, frame) in mono.iter_mut().zip(block.chunks_exact(channels)) {
                *m = frame.iter().sum::<f32>() / channels as f32;
            }
        }
        canceller.process(samples, &mono);
    }
}

/// The host of a plugin, built for each C library (`audio/build.ps1`).
const MUSL: &[u8] = include_bytes!("../../../audio/ladspa-host-musl");
const GLIBC: &[u8] = include_bytes!("../../../audio/ladspa-host-gnu");
/// Frames of each round with the host.
const FRAMES: usize = 1024;
const O_CLOEXEC: u64 = 0o2000000;
const O_CREAT_EXCL: u64 = 0o100 | 0o200;

pub struct Plugin {
    /// Its input and its output.
    to: u64,
    from: u64,
    channels: usize,
}

impl Drop for Plugin {
    fn drop(&mut self) {
        files::close(self.to);
        files::close(self.from);
    }
}

fn write_all(fd: u64, mut data: &[u8]) -> bool {
    while !data.is_empty() {
        let n = files::write(fd, data);
        if n <= 0 {
            return false;
        }
        data = &data[n as usize..];
    }
    true
}

fn read_all(fd: u64, mut data: &mut [u8]) -> bool {
    while !data.is_empty() {
        let n = files::read(fd, data);
        if n <= 0 {
            return false;
        }
        data = &mut data[n as usize..];
    }
    true
}

/// The path of the host for the C library of this container.
fn install() -> Option<String> {
    let musl = files::open_at(AT_FDCWD, "/lib/ld-musl-x86_64.so.1", 0, 0);
    let (path, program) = match u64::try_from(musl) {
        Ok(fd) => {
            files::close(fd);
            ("/tmp/.elfo-audio/ladspa-host-musl", MUSL)
        }
        Err(_) => ("/tmp/.elfo-audio/ladspa-host-gnu", GLIBC),
    };
    match u64::try_from(files::open_at(AT_FDCWD, path, 1 | O_CREAT_EXCL, 0o755)) {
        Ok(fd) => {
            let written = write_all(fd, program);
            files::close(fd);
            written.then(|| path.to_string())
        }
        // Already there.
        Err(_) => Some(path.to_string()),
    }
}

impl Plugin {
    /// Starts the host for the plugin; None if it cannot run it. `rest` is the controls and the
    /// port maps, as the module got them.
    pub fn start(
        plugin: &str,
        label: &str,
        rate: u32,
        channels: usize,
        rest: [&str; 3],
    ) -> Option<Plugin> {
        let path = install()?;
        let mut argv = vec![
            path.clone(),
            plugin.to_string(),
            label.to_string(),
            rate.to_string(),
            channels.to_string(),
        ];
        argv.extend(rest.map(str::to_string));
        let (input, to) = files::create_pipe(O_CLOEXEC).ok()?;
        let Ok((from, output)) = files::create_pipe(O_CLOEXEC) else {
            files::close(input);
            files::close(to);
            return None;
        };
        let mut process = std::ptr::null_mut();
        let pid = crate::process::clone_hidden(&mut process);
        if pid == 0 {
            crate::threads::register_main();
            files::dup2(input, 0);
            files::dup2(output, 1);
            for fd in [input, output, to, from] {
                files::close(fd);
            }
            let env = std::env::var("LADSPA_PATH")
                .map(|p| format!("LADSPA_PATH={p}"))
                .into_iter()
                .collect();
            if let Ok(p) = crate::exec::program(path, argv, env) {
                crate::loader::replace(p);
            }
            crate::process::exit(127);
        }
        files::close(input);
        files::close(output);
        if pid > 0 {
            // SAFETY: the child's handle, which nobody waits on.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(process) };
        }
        let host = Plugin { to, from, channels };
        let mut ready = [0u8];
        (pid > 0 && read_all(host.from, &mut ready)).then_some(host)
    }

    /// The block as the plugin changes it; as it was if the host has ended.
    fn process(&mut self, block: &[f32]) -> Vec<f32> {
        let mut out = Vec::with_capacity(block.len());
        for part in block.chunks(FRAMES * self.channels) {
            let frames = (part.len() / self.channels) as u32;
            let mut message = frames.to_le_bytes().to_vec();
            message.extend(part.iter().flat_map(|v| v.to_le_bytes()));
            let mut reply = vec![0; part.len() * 4];
            if !write_all(self.to, &message) || !read_all(self.from, &mut reply) {
                return block.to_vec();
            }
            out.extend(
                reply
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b)),
            );
        }
        out
    }
}
