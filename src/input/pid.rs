//! Force feedback of the wheels and joysticks of the USB PID class, as `hid-pidff` drives them.
//! The reports are built with `hid.dll` from the descriptor of the device.

use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HIDP_BUTTON_CAPS, HIDP_CAPS, HIDP_LINK_COLLECTION_NODE, HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS,
};

use super::ff::{self, Condition, Effect, Envelope, Force};
use super::hid::{self, Api, Preparsed};
use crate::sys::errno::{EINVAL, ENOSPC};

const EIO: i64 = 5;
const EREMOTEIO: i64 = 121;

/// `HidP_Output` and `HidP_Feature`.
const OUTPUT: i32 = 1;
const FEATURE: i32 = 2;

/// The usage page of the class.
const PAGE: u16 = 0x0f;
// The reports, by the usage of their collection.
const SET_EFFECT: u16 = 0x21;
const SET_ENVELOPE: u16 = 0x5a;
const SET_CONDITION: u16 = 0x5f;
const SET_PERIODIC: u16 = 0x6e;
const SET_CONSTANT: u16 = 0x73;
const SET_RAMP: u16 = 0x74;
const EFFECT_OPERATION: u16 = 0x77;
const DEVICE_GAIN: u16 = 0x7d;
const POOL: u16 = 0x7f;
const BLOCK_LOAD: u16 = 0x89;
const BLOCK_FREE: u16 = 0x90;
const DEVICE_CONTROL: u16 = 0x96;
const CREATE_EFFECT: u16 = 0xab;
const REPORTS: [u16; 13] = [
    SET_EFFECT,
    SET_ENVELOPE,
    SET_CONDITION,
    SET_PERIODIC,
    SET_CONSTANT,
    SET_RAMP,
    EFFECT_OPERATION,
    DEVICE_GAIN,
    POOL,
    BLOCK_LOAD,
    BLOCK_FREE,
    DEVICE_CONTROL,
    CREATE_EFFECT,
];
/// Those a device must have.
const REQUIRED: [u16; 8] = [
    SET_EFFECT,
    EFFECT_OPERATION,
    DEVICE_GAIN,
    POOL,
    BLOCK_LOAD,
    BLOCK_FREE,
    DEVICE_CONTROL,
    CREATE_EFFECT,
];

// Fields and the collections of selectors.
const BLOCK_INDEX: u16 = 0x22;
const BLOCK_OFFSET: u16 = 0x23;
const EFFECT_TYPE: u16 = 0x25;
const DURATION: u16 = 0x50;
const GAIN: u16 = 0x52;
const TRIGGER_BUTTON: u16 = 0x53;
const TRIGGER_INTERVAL: u16 = 0x54;
const DIRECTION_ENABLE: u16 = 0x56;
const DIRECTION: u16 = 0x57;
const ATTACK_LEVEL: u16 = 0x5b;
const ATTACK_TIME: u16 = 0x5c;
const FADE_LEVEL: u16 = 0x5d;
const FADE_TIME: u16 = 0x5e;
const CENTER: u16 = 0x60;
const POSITIVE_COEFFICIENT: u16 = 0x61;
const NEGATIVE_COEFFICIENT: u16 = 0x62;
const POSITIVE_SATURATION: u16 = 0x63;
const NEGATIVE_SATURATION: u16 = 0x64;
const DEAD_BAND: u16 = 0x65;
const OFFSET: u16 = 0x6f;
const MAGNITUDE: u16 = 0x70;
const PHASE: u16 = 0x71;
const PERIOD: u16 = 0x72;
const RAMP_START: u16 = 0x75;
const RAMP_END: u16 = 0x76;
const OPERATION: u16 = 0x78;
const OPERATION_START: u16 = 0x79;
const OPERATION_STOP: u16 = 0x7b;
const LOOP_COUNT: u16 = 0x7c;
const GAIN_VALUE: u16 = 0x7e;
const LOAD_STATUS: u16 = 0x8b;
const LOAD_SUCCESS: u16 = 0x8c;
const LOAD_FULL: u16 = 0x8d;
const LOAD_ERROR: u16 = 0x8e;
const ENABLE_ACTUATORS: u16 = 0x97;
const STOP_ALL: u16 = 0x99;
const RESET: u16 = 0x9a;
const START_DELAY: u16 = 0xa7;
const MANAGED_POOL: u16 = 0xa9;

/// The effect types and the codes of `ff_effect` they are.
const TYPES: [(u16, u16); 11] = [
    (0x26, ff::CONSTANT),
    (0x27, ff::RAMP),
    (0x30, ff::SQUARE),
    (0x31, ff::SINE),
    (0x32, ff::TRIANGLE),
    (0x33, ff::SAW_UP),
    (0x34, ff::SAW_DOWN),
    (0x40, ff::SPRING),
    (0x41, ff::DAMPER),
    (0x42, ff::INERTIA),
    (0x43, ff::FRICTION),
];

/// How the reports reach the device.
pub trait Port: Send {
    fn output(&mut self, report: &[u8]) -> bool;
    fn set_feature(&mut self, report: &[u8]) -> bool;
    /// Fills the report whose id its first byte is.
    fn get_feature(&mut self, report: &mut [u8]) -> bool;
}

/// One usage a report to the device can carry.
#[derive(Clone, Copy, Debug)]
struct Field {
    report: u16,
    feature: bool,
    id: u8,
    /// Its link collection, and the usage of that.
    collection: u16,
    parent: u16,
    page: u16,
    usage: u16,
    min: i32,
    max: i32,
    bits: u16,
    exponent: i32,
}

impl Field {
    /// `pidff_rescale`: 0 to `max` onto the logical range.
    fn rescale(&self, value: i32, max: i32) -> i32 {
        let range = i64::from(self.max) - i64::from(self.min);
        (i64::from(value) * range / i64::from(max)) as i32 + self.min
    }

    /// `pidff_set_signed`.
    fn signed(&self, value: i16) -> i32 {
        let value = i32::from(value);
        if self.min < 0 {
            let end = if value > 0 { self.max } else { self.min };
            let full = if value > 0 { 32767 } else { -32768 };
            (i64::from(value) * i64::from(end) / full) as i32
        } else if value < 0 {
            self.rescale(-value, 32768)
        } else {
            self.rescale(value, 32767)
        }
    }

    /// Milliseconds in the unit of the field.
    fn time(&self, ms: u16) -> i32 {
        let mut time = i64::from(ms);
        for _ in self.exponent..-3 {
            time *= 10;
        }
        for _ in -3..self.exponent {
            time /= 10;
        }
        time.clamp(self.min.into(), self.max.max(self.min).into()) as i32
    }
}

pub struct Pid {
    api: &'static Api,
    preparsed: Preparsed,
    fields: Vec<Field>,
    output_length: usize,
    feature_length: usize,
    port: Box<dyn Port>,
    /// The `FF_*` codes it plays.
    pub bits: u128,
    /// Effects it holds at once.
    pub effects: u8,
}

/// A report being built.
struct Report {
    of: u16,
    feature: bool,
    data: Vec<u8>,
}

/// The fields of the output and feature reports of the class.
///
/// # Safety
/// `preparsed` and `caps` are those of one device.
unsafe fn fields(api: &Api, preparsed: Preparsed, caps: &HIDP_CAPS) -> Vec<Field> {
    let mut length = u32::from(caps.NumberLinkCollectionNodes);
    let mut all = Vec::new();
    // SAFETY: arrays of the sizes the device gave; `IsRange` says which member of a union is set.
    unsafe {
        let mut nodes: Vec<HIDP_LINK_COLLECTION_NODE> = vec![std::mem::zeroed(); length as usize];
        if length == 0
            || (api.link_nodes)(nodes.as_mut_ptr(), &mut length, preparsed) != HIDP_STATUS_SUCCESS
        {
            return all;
        }
        let report_of = |mut at: u16| {
            // A descriptor cannot nest deeper than its collections.
            for _ in 0..nodes.len() {
                let node = nodes.get(usize::from(at))?;
                if node.LinkUsagePage == PAGE && REPORTS.contains(&node.LinkUsage) {
                    return Some(node.LinkUsage);
                }
                if at == 0 {
                    break;
                }
                at = node.Parent;
            }
            None
        };
        let parent = |at: u16| nodes.get(usize::from(at)).map_or(0, |n| n.LinkUsage);
        for (kind, buttons, values) in [
            (
                OUTPUT,
                caps.NumberOutputButtonCaps,
                caps.NumberOutputValueCaps,
            ),
            (
                FEATURE,
                caps.NumberFeatureButtonCaps,
                caps.NumberFeatureValueCaps,
            ),
        ] {
            let mut n = buttons;
            let mut list: Vec<HIDP_BUTTON_CAPS> = vec![std::mem::zeroed(); n.into()];
            if n > 0
                && (api.button_caps)(kind, list.as_mut_ptr(), &mut n, preparsed)
                    == HIDP_STATUS_SUCCESS
            {
                for c in &list[..n.into()] {
                    let Some(report) = report_of(c.LinkCollection) else {
                        continue;
                    };
                    let (first, last) = if c.IsRange != 0 {
                        (c.Anonymous.Range.UsageMin, c.Anonymous.Range.UsageMax)
                    } else {
                        (c.Anonymous.NotRange.Usage, c.Anonymous.NotRange.Usage)
                    };
                    all.extend((first..=last).take(64).map(|usage| Field {
                        report,
                        feature: kind == FEATURE,
                        id: c.ReportID,
                        collection: c.LinkCollection,
                        parent: parent(c.LinkCollection),
                        page: c.UsagePage,
                        usage,
                        min: 0,
                        max: 1,
                        bits: 1,
                        exponent: 0,
                    }));
                }
            }
            let mut n = values;
            let mut list: Vec<HIDP_VALUE_CAPS> = vec![std::mem::zeroed(); n.into()];
            if n > 0
                && (api.value_caps)(kind, list.as_mut_ptr(), &mut n, preparsed)
                    == HIDP_STATUS_SUCCESS
            {
                for c in &list[..n.into()] {
                    let Some(report) = report_of(c.LinkCollection) else {
                        continue;
                    };
                    let (first, last) = if c.IsRange != 0 {
                        (c.Anonymous.Range.UsageMin, c.Anonymous.Range.UsageMax)
                    } else {
                        (c.Anonymous.NotRange.Usage, c.Anonymous.NotRange.Usage)
                    };
                    let bits = c.BitSize.min(32);
                    let (min, mut max) = (c.LogicalMin, c.LogicalMax);
                    // An unsigned range written with its top bit set.
                    if max < min && bits < 32 {
                        max &= ((1i64 << bits) - 1) as i32;
                    }
                    all.extend((first..=last).take(16).map(|usage| Field {
                        report,
                        feature: kind == FEATURE,
                        id: c.ReportID,
                        collection: c.LinkCollection,
                        parent: parent(c.LinkCollection),
                        page: c.UsagePage,
                        usage,
                        min,
                        max,
                        bits,
                        // A nibble in two's complement.
                        exponent: ((c.UnitsExp as i32) << 28) >> 28,
                    }));
                }
            }
        }
    }
    all
}

impl Pid {
    /// Takes the force feedback of a device over, as the driver's probe does; `None` if it has
    /// none that can be driven.
    ///
    /// `first` is whether no one else drives the device, which is then reset.
    ///
    /// # Safety
    /// `preparsed` and `caps` are those of the device `port` writes to, and `preparsed` outlives
    /// this value.
    pub unsafe fn new(
        preparsed: Preparsed,
        caps: &HIDP_CAPS,
        port: Box<dyn Port>,
        first: bool,
    ) -> Option<Pid> {
        let api = hid::api()?;
        let mut pid = Pid {
            api,
            preparsed,
            // SAFETY: as the caller promises.
            fields: unsafe { fields(api, preparsed, caps) },
            output_length: caps.OutputReportByteLength.into(),
            feature_length: caps.FeatureReportByteLength.into(),
            port,
            bits: 0,
            effects: 0,
        };
        let has = |pid: &Pid, report| pid.fields.iter().any(|f| f.report == report);
        if !REQUIRED.iter().all(|&r| has(&pid, r)) {
            return None;
        }
        for (usage, code) in TYPES {
            if [SET_EFFECT, CREATE_EFFECT]
                .iter()
                .all(|&r| pid.selector(r, EFFECT_TYPE, usage).is_some())
            {
                pid.bits |= ff::bit(code);
                if (ff::SQUARE..=ff::SAW_DOWN).contains(&code) {
                    pid.bits |= ff::bit(ff::PERIODIC);
                }
            }
        }
        let cleared: [(u16, &[u16]); 5] = [
            (SET_ENVELOPE, &[ff::CONSTANT, ff::RAMP, ff::PERIODIC]),
            (SET_CONSTANT, &[ff::CONSTANT]),
            (SET_RAMP, &[ff::RAMP]),
            (
                SET_CONDITION,
                &[ff::SPRING, ff::DAMPER, ff::FRICTION, ff::INERTIA],
            ),
            (SET_PERIODIC, &[ff::PERIODIC]),
        ];
        for (report, codes) in cleared {
            if !has(&pid, report) {
                for &code in codes {
                    pid.bits &= !ff::bit(code);
                }
            }
        }
        let block = pid.field(BLOCK_LOAD, BLOCK_INDEX)?;
        pid.effects = (i64::from(block.max) - i64::from(block.min) + 1).clamp(0, 64) as u8;
        if pid.effects == 0 || !pid.managed() {
            return None;
        }
        if first {
            pid.control(RESET);
            pid.control(RESET);
            pid.control(STOP_ALL);
            pid.control(ENABLE_ACTUATORS);
        }
        if pid.field(DEVICE_GAIN, GAIN_VALUE).is_some() {
            pid.bits |= ff::bit(ff::GAIN);
            if first {
                pid.gain(0xffff);
            }
        }
        // A device that gives the second block first keeps the first one for its own spring,
        // which autocentering sets.
        let probe = TYPES
            .iter()
            .find(|t| pid.selector(CREATE_EFFECT, EFFECT_TYPE, t.0).is_some())
            .map(|t| t.0)?;
        if let Ok(at) = pid.allocate(probe) {
            if i32::from(at) == block.min + 1 {
                pid.bits |= ff::bit(ff::AUTOCENTER);
                pid.autocenter(0xffff);
            }
            pid.erase(at);
        }
        Some(pid)
    }

    fn field(&self, report: u16, usage: u16) -> Option<Field> {
        self.fields
            .iter()
            .find(|f| f.report == report && f.page == PAGE && f.usage == usage)
            .copied()
    }

    /// The selector `usage` of the collection `group` of a report.
    fn selector(&self, report: u16, group: u16, usage: u16) -> Option<Field> {
        self.fields
            .iter()
            .find(|f| f.report == report && f.parent == group && f.page == PAGE && f.usage == usage)
            .copied()
    }

    /// An empty report; `None` if the device has not this one.
    fn report(&self, of: u16) -> Option<Report> {
        let field = self.fields.iter().find(|f| f.report == of)?;
        let length = if field.feature {
            self.feature_length
        } else {
            self.output_length
        };
        // Zeroed, with its id: all the functions that fill it ask for.
        let mut data = vec![0; length];
        *data.first_mut()? = field.id;
        Some(Report {
            of,
            feature: field.feature,
            data,
        })
    }

    fn put(&self, report: &mut Report, field: Field, value: i32) {
        let kind = if report.feature { FEATURE } else { OUTPUT };
        // SAFETY: a report of the device and its length; a field of another report is refused.
        unsafe {
            (self.api.set_value)(
                kind,
                field.page,
                field.collection,
                field.usage,
                value as u32,
                self.preparsed,
                report.data.as_mut_ptr(),
                report.data.len() as u32,
            )
        };
    }

    /// Sets a field the report may not have, its value made from the field.
    fn set(&self, report: &mut Report, usage: u16, value: impl FnOnce(&Field) -> i32) {
        if let Some(field) = self.field(report.of, usage) {
            self.put(report, field, value(&field));
        }
    }

    /// Holds a button of the report, which a selector or a single bit is.
    fn press(&self, report: &mut Report, field: Field) {
        let kind = if report.feature { FEATURE } else { OUTPUT };
        let mut usage = field.usage;
        let mut count = 1;
        // SAFETY: a report of the device and its length, and one usage.
        unsafe {
            (self.api.set_usages)(
                kind,
                field.page,
                field.collection,
                &mut usage,
                &mut count,
                self.preparsed,
                report.data.as_mut_ptr(),
                report.data.len() as u32,
            )
        };
    }

    fn select(&self, report: &mut Report, group: u16, usage: u16) {
        if let Some(field) = self.selector(report.of, group, usage) {
            self.press(report, field);
        }
    }

    fn send(&mut self, report: &Report) -> bool {
        if report.feature {
            self.port.set_feature(&report.data)
        } else {
            self.port.output(&report.data)
        }
    }

    /// The buttons held in a report read from the device.
    fn held(&self, field: Field, data: &mut [u8]) -> Vec<u16> {
        let mut usages = [0u16; 64];
        let mut count = usages.len() as u32;
        // SAFETY: a report of the device and its length, and a buffer of usages.
        let status = unsafe {
            (self.api.usages)(
                FEATURE,
                field.page,
                field.collection,
                usages.as_mut_ptr(),
                &mut count,
                self.preparsed,
                data.as_ptr(),
                data.len() as u32,
            )
        };
        if status != HIDP_STATUS_SUCCESS {
            return Vec::new();
        }
        usages[..count as usize].to_vec()
    }

    fn value(&self, field: Field, data: &[u8]) -> Option<u32> {
        let mut value = 0;
        // SAFETY: a report of the device, its length and an output value.
        let status = unsafe {
            (self.api.value)(
                FEATURE,
                field.page,
                field.collection,
                field.usage,
                &mut value,
                self.preparsed,
                data.as_ptr(),
                data.len() as u32,
            )
        };
        (status == HIDP_STATUS_SUCCESS).then_some(value)
    }

    /// Whether the device manages the memory of its effects, which the driver needs.
    fn managed(&mut self) -> bool {
        let (Some(mut report), Some(field)) = (self.report(POOL), self.field(POOL, MANAGED_POOL))
        else {
            return false;
        };
        report.feature
            && self.port.get_feature(&mut report.data)
            && self.held(field, &mut report.data).contains(&MANAGED_POOL)
    }

    /// Asks the device for a block for an effect of a type.
    fn allocate(&mut self, kind: u16) -> Result<u8, i64> {
        let mut create = self.report(CREATE_EFFECT).ok_or(-EIO)?;
        self.select(&mut create, EFFECT_TYPE, kind);
        if !self.send(&create) {
            return Err(-EIO);
        }
        let index = self.field(BLOCK_LOAD, BLOCK_INDEX).ok_or(-EIO)?;
        let status = self
            .fields
            .iter()
            .find(|f| f.report == BLOCK_LOAD && f.parent == LOAD_STATUS)
            .copied()
            .ok_or(-EIO)?;
        for _ in 0..60 {
            let mut load = self.report(BLOCK_LOAD).ok_or(-EIO)?;
            if !self.port.get_feature(&mut load.data) {
                return Err(-EIO);
            }
            let held = self.held(status, &mut load.data);
            if held.contains(&LOAD_SUCCESS) {
                return self.value(index, &load.data).map(|v| v as u8).ok_or(-EIO);
            }
            if held.contains(&LOAD_FULL) {
                return Err(-ENOSPC);
            }
            if held.contains(&LOAD_ERROR) {
                return Err(-EREMOTEIO);
            }
        }
        Err(-EIO)
    }

    /// A report about one block.
    fn about(&self, of: u16, block: u8) -> Option<Report> {
        let mut report = self.report(of)?;
        self.set(&mut report, BLOCK_INDEX, |_| block.into());
        Some(report)
    }

    fn control(&mut self, command: u16) {
        if let Some(mut report) = self.report(DEVICE_CONTROL) {
            self.select(&mut report, DEVICE_CONTROL, command);
            self.send(&report);
        }
    }

    /// The Set Effect report of a block.
    fn effect(&self, block: u8, kind: u16, e: &Effect) -> Option<Report> {
        let mut r = self.about(SET_EFFECT, block)?;
        self.select(&mut r, EFFECT_TYPE, kind);
        self.set(&mut r, DURATION, |f| {
            if matches!(e.length, 0 | 0xffff) {
                ((1u64 << f.bits.clamp(1, 32)) - 1) as i32
            } else {
                f.time(e.length)
            }
        });
        let button = self
            .field(SET_EFFECT, TRIGGER_BUTTON)
            .is_some_and(|f| i32::from(e.button) <= f.max);
        self.set(&mut r, TRIGGER_BUTTON, |_| {
            if button { e.button.into() } else { 0 }
        });
        self.set(&mut r, TRIGGER_INTERVAL, |f| {
            if button { f.time(e.interval) } else { 0 }
        });
        self.set(&mut r, GAIN, |f| f.max);
        // A bit, which hid.dll takes as a button.
        if let Some(f) = self.field(SET_EFFECT, DIRECTION_ENABLE) {
            if f.bits == 1 {
                self.press(&mut r, f);
            } else {
                self.put(&mut r, f, 1);
            }
        }
        if let Some(&f) = self
            .fields
            .iter()
            .find(|f| f.report == SET_EFFECT && f.parent == DIRECTION)
        {
            self.put(&mut r, f, f.rescale(e.direction.into(), 0xffff));
        }
        self.set(&mut r, START_DELAY, |f| f.time(e.delay));
        Some(r)
    }

    fn envelope(&mut self, block: u8, e: Envelope) {
        if e == Envelope::default() {
            return;
        }
        let Some(mut r) = self.about(SET_ENVELOPE, block) else {
            return;
        };
        for (usage, level) in [(ATTACK_LEVEL, e.attack_level), (FADE_LEVEL, e.fade_level)] {
            self.set(&mut r, usage, |f| {
                f.rescale(level.min(0x7fff).into(), 0x7fff)
            });
        }
        self.set(&mut r, ATTACK_TIME, |f| f.time(e.attack_length));
        self.set(&mut r, FADE_TIME, |f| f.time(e.fade_length));
        self.send(&r);
    }

    fn conditions(&mut self, block: u8, axes: [Condition; 2]) {
        let count = if self.field(SET_CONDITION, BLOCK_OFFSET).is_some() {
            2
        } else {
            1
        };
        for (n, c) in axes.into_iter().take(count).enumerate() {
            let Some(mut r) = self.about(SET_CONDITION, block) else {
                return;
            };
            self.set(&mut r, BLOCK_OFFSET, |_| n as i32);
            self.set(&mut r, CENTER, |f| f.signed(c.center));
            self.set(&mut r, POSITIVE_COEFFICIENT, |f| f.signed(c.right_coeff));
            self.set(&mut r, NEGATIVE_COEFFICIENT, |f| f.signed(c.left_coeff));
            self.set(&mut r, POSITIVE_SATURATION, |f| {
                f.rescale(c.right_saturation.into(), 0xffff)
            });
            self.set(&mut r, NEGATIVE_SATURATION, |f| {
                f.signed(c.left_saturation as i16)
            });
            self.set(&mut r, DEAD_BAND, |f| f.rescale(c.deadband.into(), 0xffff));
            self.send(&r);
        }
    }

    /// Sends an effect to its block, a new one unless given. The effect is one of `bits`.
    pub fn upload(&mut self, block: Option<u8>, e: &Effect) -> Result<u8, i64> {
        let code = match e.force {
            Force::Periodic { waveform, .. } => waveform,
            _ => e.kind,
        };
        let kind = TYPES
            .iter()
            .find(|t| t.1 == code)
            .map(|t| t.0)
            .ok_or(-EINVAL)?;
        let block = match block {
            Some(b) => b,
            None => self.allocate(kind)?,
        };
        if let Force::Condition(axes) = e.force {
            if let Some(r) = self.effect(block, kind, e) {
                self.send(&r);
            }
            self.conditions(block, axes);
            return Ok(block);
        }
        let r = self.effect(block, kind, e).ok_or(-EIO)?;
        self.send(&r);
        let envelope = match e.force {
            Force::Constant { level, envelope } => {
                if let Some(mut r) = self.about(SET_CONSTANT, block) {
                    self.set(&mut r, MAGNITUDE, |f| f.signed(level));
                    self.send(&r);
                }
                envelope
            }
            Force::Periodic {
                period,
                magnitude,
                offset,
                phase,
                envelope,
                ..
            } => {
                if let Some(mut r) = self.about(SET_PERIODIC, block) {
                    self.set(&mut r, MAGNITUDE, |f| f.signed(magnitude));
                    self.set(&mut r, OFFSET, |f| f.signed(offset));
                    self.set(&mut r, PHASE, |f| f.rescale(phase.into(), 0xffff));
                    self.set(&mut r, PERIOD, |f| f.time(period));
                    self.send(&r);
                }
                envelope
            }
            Force::Ramp {
                start,
                end,
                envelope,
            } => {
                if let Some(mut r) = self.about(SET_RAMP, block) {
                    self.set(&mut r, RAMP_START, |f| f.signed(start));
                    self.set(&mut r, RAMP_END, |f| f.signed(end));
                    self.send(&r);
                }
                envelope
            }
            Force::Rumble { .. } | Force::Condition(_) => return Err(-EINVAL),
        };
        self.envelope(block, envelope);
        Ok(block)
    }

    /// Plays a block `count` times, or stops it for 0.
    pub fn play(&mut self, block: u8, count: i32) {
        let Some(mut r) = self.about(EFFECT_OPERATION, block) else {
            return;
        };
        if count <= 0 {
            self.select(&mut r, OPERATION, OPERATION_STOP);
        } else {
            self.select(&mut r, OPERATION, OPERATION_START);
            self.set(&mut r, LOOP_COUNT, |f| count.min(f.max));
        }
        self.send(&r);
    }

    pub fn erase(&mut self, block: u8) {
        self.play(block, 0);
        if let Some(r) = self.about(BLOCK_FREE, block) {
            self.send(&r);
        }
    }

    pub fn gain(&mut self, gain: u16) {
        if let Some(mut r) = self.report(DEVICE_GAIN) {
            self.set(&mut r, GAIN_VALUE, |f| f.rescale(gain.into(), 0xffff));
            self.send(&r);
        }
    }

    /// The device's own spring, in its first block.
    pub fn autocenter(&mut self, magnitude: u16) {
        let Some(block) = self.field(BLOCK_LOAD, BLOCK_INDEX).map(|f| f.min as u8) else {
            return;
        };
        if magnitude == 0 {
            self.play(block, 0);
            return;
        }
        self.play(block, 1);
        let spring = Effect {
            kind: ff::SPRING,
            id: 0,
            direction: 0,
            button: 0,
            interval: 0,
            length: 0,
            delay: 0,
            force: Force::Condition(Default::default()),
        };
        if let Some(mut r) = self.effect(block, 0x40, &spring) {
            self.set(&mut r, GAIN, |f| f.rescale(magnitude.into(), 0xffff));
            self.send(&r);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::synth;
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A wheel of the PID class, as the specification lays its reports out.
    #[rustfmt::skip]
    const WHEEL: &[u8] = &[
        0x05, 0x01, 0x09, 0x04, 0xa1, 0x01,
        // Input: one axis.
        0x85, 0x01, 0x09, 0x30, 0x15, 0x00, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x01, 0x81, 0x02,
        0x05, 0x0f,
        // Set Effect.
        0x09, 0x21, 0xa1, 0x02, 0x85, 0x11,
        0x09, 0x22, 0x15, 0x01, 0x25, 0x28, 0x75, 0x08, 0x95, 0x01, 0x91, 0x02,
        0x09, 0x25, 0xa1, 0x02,
        0x09, 0x26, 0x09, 0x27, 0x09, 0x30, 0x09, 0x31, 0x09, 0x32, 0x09, 0x33, 0x09, 0x34,
        0x09, 0x40, 0x09, 0x41, 0x09, 0x42, 0x09, 0x43,
        0x15, 0x01, 0x25, 0x0b, 0x75, 0x08, 0x95, 0x01, 0x91, 0x00, 0xc0,
        0x09, 0x50, 0x09, 0x54, 0x09, 0xa7, 0x15, 0x00, 0x27, 0xff, 0xff, 0x00, 0x00,
        0x66, 0x01, 0x10, 0x55, 0x0d, 0x75, 0x10, 0x95, 0x03, 0x91, 0x02, 0x65, 0x00, 0x55, 0x00,
        0x09, 0x52, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x01, 0x91, 0x02,
        0x09, 0x53, 0x25, 0x08, 0x91, 0x02,
        0x09, 0x56, 0x25, 0x01, 0x75, 0x01, 0x91, 0x02, 0x75, 0x07, 0x91, 0x03,
        0x09, 0x57, 0xa1, 0x02, 0x05, 0x0a, 0x09, 0x01, 0x09, 0x02,
        0x27, 0xa0, 0x8c, 0x00, 0x00, 0x75, 0x10, 0x95, 0x02, 0x91, 0x02, 0xc0,
        0x05, 0x0f, 0xc0,
        // Set Envelope.
        0x09, 0x5a, 0xa1, 0x02, 0x85, 0x12,
        0x09, 0x22, 0x25, 0x28, 0x75, 0x08, 0x95, 0x01, 0x91, 0x02,
        0x09, 0x5b, 0x09, 0x5d, 0x26, 0xff, 0x00, 0x95, 0x02, 0x91, 0x02,
        0x09, 0x5c, 0x09, 0x5e, 0x27, 0xff, 0xff, 0x00, 0x00, 0x66, 0x01, 0x10, 0x55, 0x0d,
        0x75, 0x10, 0x91, 0x02, 0x65, 0x00, 0x55, 0x00, 0xc0,
        // Set Condition.
        0x09, 0x5f, 0xa1, 0x02, 0x85, 0x13,
        0x09, 0x22, 0x25, 0x28, 0x75, 0x08, 0x95, 0x01, 0x91, 0x02,
        0x09, 0x23, 0x25, 0x01, 0x91, 0x02,
        0x09, 0x60, 0x09, 0x61, 0x09, 0x62, 0x15, 0x80, 0x25, 0x7f, 0x95, 0x03, 0x91, 0x02,
        0x09, 0x63, 0x09, 0x64, 0x09, 0x65, 0x15, 0x00, 0x26, 0xff, 0x00, 0x91, 0x02, 0xc0,
        // Set Periodic.
        0x09, 0x6e, 0xa1, 0x02, 0x85, 0x14,
        0x09, 0x22, 0x25, 0x28, 0x95, 0x01, 0x91, 0x02,
        0x09, 0x70, 0x26, 0xff, 0x00, 0x91, 0x02,
        0x09, 0x6f, 0x15, 0x80, 0x25, 0x7f, 0x91, 0x02,
        0x09, 0x71, 0x15, 0x00, 0x26, 0xff, 0x00, 0x91, 0x02,
        0x09, 0x72, 0x27, 0xff, 0xff, 0x00, 0x00, 0x66, 0x01, 0x10, 0x55, 0x0d,
        0x75, 0x10, 0x91, 0x02, 0x65, 0x00, 0x55, 0x00, 0x75, 0x08, 0xc0,
        // Set Constant Force.
        0x09, 0x73, 0xa1, 0x02, 0x85, 0x15,
        0x09, 0x22, 0x25, 0x28, 0x91, 0x02,
        0x09, 0x70, 0x16, 0x01, 0xff, 0x26, 0xff, 0x00, 0x75, 0x10, 0x91, 0x02, 0x75, 0x08, 0xc0,
        // Set Ramp Force.
        0x09, 0x74, 0xa1, 0x02, 0x85, 0x16,
        0x09, 0x22, 0x15, 0x00, 0x25, 0x28, 0x91, 0x02,
        0x09, 0x75, 0x09, 0x76, 0x15, 0x80, 0x25, 0x7f, 0x95, 0x02, 0x91, 0x02, 0xc0,
        // Effect Operation.
        0x09, 0x77, 0xa1, 0x02, 0x85, 0x1a,
        0x09, 0x22, 0x15, 0x00, 0x25, 0x28, 0x95, 0x01, 0x91, 0x02,
        0x09, 0x78, 0xa1, 0x02, 0x09, 0x79, 0x09, 0x7a, 0x09, 0x7b,
        0x15, 0x01, 0x25, 0x03, 0x91, 0x00, 0xc0,
        0x09, 0x7c, 0x15, 0x00, 0x26, 0xff, 0x00, 0x91, 0x02, 0xc0,
        // Block Free.
        0x09, 0x90, 0xa1, 0x02, 0x85, 0x1b, 0x09, 0x22, 0x25, 0x28, 0x91, 0x02, 0xc0,
        // Device Control.
        0x09, 0x95, 0xa1, 0x02, 0x85, 0x1c, 0x09, 0x96, 0xa1, 0x02,
        0x09, 0x97, 0x09, 0x98, 0x09, 0x99, 0x09, 0x9a, 0x09, 0x9b, 0x09, 0x9c,
        0x15, 0x01, 0x25, 0x06, 0x91, 0x00, 0xc0, 0xc0,
        // Device Gain.
        0x09, 0x7d, 0xa1, 0x02, 0x85, 0x1d,
        0x09, 0x7e, 0x15, 0x00, 0x26, 0xff, 0x00, 0x91, 0x02, 0xc0,
        // Create New Effect.
        0x09, 0xab, 0xa1, 0x02, 0x85, 0x01, 0x09, 0x25, 0xa1, 0x02,
        0x09, 0x26, 0x09, 0x27, 0x09, 0x30, 0x09, 0x31, 0x09, 0x32, 0x09, 0x33, 0x09, 0x34,
        0x09, 0x40, 0x09, 0x41, 0x09, 0x42, 0x09, 0x43,
        0x15, 0x01, 0x25, 0x0b, 0xb1, 0x00, 0xc0, 0xc0,
        // Block Load.
        0x09, 0x89, 0xa1, 0x02, 0x85, 0x02,
        0x09, 0x22, 0x15, 0x01, 0x25, 0x28, 0xb1, 0x02,
        0x09, 0x8b, 0xa1, 0x02, 0x09, 0x8c, 0x09, 0x8d, 0x09, 0x8e,
        0x15, 0x01, 0x25, 0x03, 0xb1, 0x00, 0xc0, 0xc0,
        // PID Pool.
        0x09, 0x7f, 0xa1, 0x02, 0x85, 0x03,
        0x09, 0x80, 0x15, 0x00, 0x27, 0xff, 0xff, 0x00, 0x00, 0x75, 0x10, 0xb1, 0x02,
        0x09, 0xa9, 0x09, 0xaa, 0x25, 0x01, 0x75, 0x01, 0x95, 0x02, 0xb1, 0x02,
        0x75, 0x06, 0x95, 0x01, 0xb1, 0x03, 0xc0,
        0xc0,
    ];

    #[derive(Default)]
    struct Device {
        /// Every report written, and whether it was a feature report.
        sent: Vec<(bool, Vec<u8>)>,
        /// The status and block of the answers to come.
        loads: Vec<(u16, u8)>,
    }

    struct Wheel(Arc<Mutex<Device>>, Preparsed);

    impl Port for Wheel {
        fn output(&mut self, report: &[u8]) -> bool {
            self.0.lock().unwrap().sent.push((false, report.to_vec()));
            true
        }

        fn set_feature(&mut self, report: &[u8]) -> bool {
            self.0.lock().unwrap().sent.push((true, report.to_vec()));
            true
        }

        fn get_feature(&mut self, report: &mut [u8]) -> bool {
            let api = hid::api().unwrap();
            let press = |mut usage: u16, report: &mut [u8]| {
                let mut count = 1;
                // SAFETY: a report of the device and one usage.
                let status = unsafe {
                    (api.set_usages)(
                        FEATURE,
                        PAGE,
                        0,
                        &mut usage,
                        &mut count,
                        self.1,
                        report.as_mut_ptr(),
                        report.len() as u32,
                    )
                };
                assert_eq!(status, HIDP_STATUS_SUCCESS, "{usage:#x}");
            };
            match report[0] {
                3 => press(MANAGED_POOL, report),
                2 => {
                    let (status, block) = self.0.lock().unwrap().loads.remove(0);
                    press(status, report);
                    // SAFETY: a report of the device and its length.
                    unsafe {
                        (api.set_value)(
                            FEATURE,
                            PAGE,
                            0,
                            BLOCK_INDEX,
                            block.into(),
                            self.1,
                            report.as_mut_ptr(),
                            report.len() as u32,
                        );
                    }
                }
                id => panic!("feature report {id}"),
            }
            true
        }
    }

    /// What the device reads out of the reports written, one string each.
    fn read(preparsed: Preparsed, sent: &[(bool, Vec<u8>)]) -> Vec<String> {
        let api = hid::api().unwrap();
        sent.iter()
            .map(|(feature, report)| {
                let kind = if *feature { FEATURE } else { OUTPUT };
                let mut text = format!("{:02x}", report[0]);
                let mut held = [0u16; 16];
                let mut count = held.len() as u32;
                for page in [PAGE, 1] {
                    // SAFETY: a report of the device and a buffer of usages.
                    let status = unsafe {
                        (api.usages)(
                            kind,
                            page,
                            0,
                            held.as_mut_ptr(),
                            &mut count,
                            preparsed,
                            report.as_ptr(),
                            report.len() as u32,
                        )
                    };
                    if status == HIDP_STATUS_SUCCESS {
                        for usage in &held[..count as usize] {
                            text += &format!(" +{usage:x}");
                        }
                    }
                    count = held.len() as u32;
                }
                for usage in [
                    0x22, 0x23, 0x50, 0x52, 0x53, 0x5b, 0x5c, 0x60, 0x61, 0x62, 0x63, 0x64, 0x65,
                    0x6f, 0x70, 0x71, 0x72, 0x75, 0x76, 0x7c, 0x7e, 0xa7,
                ] {
                    let mut value = 0;
                    // SAFETY: a report of the device and an output value.
                    let status = unsafe {
                        (api.value)(
                            kind,
                            PAGE,
                            0,
                            usage,
                            &mut value,
                            preparsed,
                            report.as_ptr(),
                            report.len() as u32,
                        )
                    };
                    if status == HIDP_STATUS_SUCCESS && value != 0 {
                        text += &format!(" {usage:x}={value}");
                    }
                }
                let mut direction = 0;
                // SAFETY: as above.
                let status = unsafe {
                    (api.value)(
                        kind,
                        0x0a,
                        0,
                        1,
                        &mut direction,
                        preparsed,
                        report.as_ptr(),
                        report.len() as u32,
                    )
                };
                if status == HIDP_STATUS_SUCCESS && direction != 0 {
                    text += &format!(" dir={direction}");
                }
                text
            })
            .collect()
    }

    #[test]
    fn a_wheel_is_driven_as_hid_pidff_does() {
        let blob = synth::preparsed(WHEEL);
        let preparsed = blob.as_ptr() as Preparsed;
        let api = hid::api().unwrap();
        // SAFETY: the data made above and an output structure.
        let caps = unsafe {
            let mut caps: HIDP_CAPS = std::mem::zeroed();
            assert_eq!((api.caps)(preparsed, &mut caps), HIDP_STATUS_SUCCESS);
            caps
        };
        let device = Arc::new(Mutex::new(Device::default()));
        // The probe of autocentering gets the second block.
        device.lock().unwrap().loads.push((LOAD_SUCCESS, 2));
        let port = Box::new(Wheel(device.clone(), preparsed));
        // SAFETY: the data and capabilities of the same descriptor, which outlives it.
        let mut pid = unsafe { Pid::new(preparsed, &caps, port, true) }.unwrap();
        assert_eq!(pid.effects, 40);
        let all = TYPES.iter().fold(0, |bits, t| bits | ff::bit(t.1));
        assert_eq!(
            pid.bits,
            all | ff::bit(ff::PERIODIC) | ff::bit(ff::GAIN) | ff::bit(ff::AUTOCENTER)
        );
        let take = || std::mem::take(&mut device.lock().unwrap().sent);
        assert_eq!(
            read(preparsed, &take()),
            [
                // Reset twice, stop all, enable; full gain.
                "1c +9a",
                "1c +9a",
                "1c +99",
                "1c +97",
                "1d 7e=255",
                // The probe: a block, the spring of the device set, and the block given back.
                "01 +26",
                "1a +79 22=1 7c=1",
                "11 +40 +56 22=1 50=65535 52=255",
                "1a +7b 22=2",
                "1b 22=2",
            ]
        );

        let mut bytes = [0u8; ff::SIZE];
        for (at, v) in [
            (0, ff::CONSTANT),
            (2, 0xffff),
            (4, 0x4000),
            (10, 1000),
            (12, 20),
            (16, 0x4000),
            (18, 100),
            (20, 0x7fff),
        ] {
            bytes[at..at + 2].copy_from_slice(&v.to_le_bytes());
        }
        let constant = Effect::parse(&bytes).unwrap();
        device.lock().unwrap().loads.push((LOAD_SUCCESS, 3));
        assert_eq!(pid.upload(None, &constant), Ok(3));
        assert_eq!(
            read(preparsed, &take()),
            [
                "01 +26",
                "11 +26 +56 22=3 50=1000 52=255 a7=20 dir=9000",
                "15 22=3 70=127",
                "12 22=3 5b=255 5c=100",
            ]
        );
        pid.play(3, 2);
        pid.play(3, 0);
        pid.gain(0x8000);
        assert_eq!(
            read(preparsed, &take()),
            ["1a +79 22=3 7c=2", "1a +7b 22=3", "1d 7e=127"]
        );

        // An update stays in its block.
        let periodic = Effect {
            kind: ff::PERIODIC,
            length: 0,
            delay: 0,
            direction: 0,
            force: Force::Periodic {
                waveform: ff::SINE,
                period: 40,
                magnitude: 0x7fff,
                offset: -0x8000,
                phase: 0x8000,
                envelope: Envelope::default(),
            },
            ..constant
        };
        assert_eq!(pid.upload(Some(3), &periodic), Ok(3));
        assert_eq!(
            read(preparsed, &take()),
            [
                "11 +31 +56 22=3 50=65535 52=255",
                // -128 as eight bits.
                "14 22=3 6f=128 70=255 71=127 72=40",
            ]
        );

        let condition = Condition {
            right_saturation: 0xffff,
            left_saturation: 0x7fff,
            right_coeff: 0x7fff,
            left_coeff: -0x8000,
            deadband: 0,
            center: 0,
        };
        let spring = Effect {
            kind: ff::SPRING,
            length: 0,
            delay: 0,
            direction: 0,
            force: Force::Condition([condition, Condition::default()]),
            ..constant
        };
        device.lock().unwrap().loads.push((LOAD_SUCCESS, 4));
        assert_eq!(pid.upload(None, &spring), Ok(4));
        assert_eq!(
            read(preparsed, &take()),
            [
                "01 +40",
                "11 +40 +56 22=4 50=65535 52=255",
                "13 22=4 61=127 62=128 63=255 64=255",
                "13 22=4 23=1",
            ]
        );

        pid.erase(4);
        assert_eq!(read(preparsed, &take()), ["1a +7b 22=4", "1b 22=4"]);
        device.lock().unwrap().loads.push((LOAD_FULL, 0));
        assert_eq!(pid.upload(None, &spring), Err(-ENOSPC));
    }
}
