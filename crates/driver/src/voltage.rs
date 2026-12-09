// SPDX-License-Identifier: GPL-3.0-or-later
use crate::curve::{BoostTable, CurveV3};
use crate::{
    nvml::Device,
    vf::{VfLock, VfPoint},
};
use libloading::Library;
use std::ffi::c_void;
use std::num::NonZeroU32;

type GpuHandle = *mut c_void;
type Query = extern "C" fn(u32) -> *mut c_void;
type End = extern "C" fn() -> i32;
type Enumerate = extern "C" fn(*mut GpuHandle, &mut u32) -> i32;
type PciIds = extern "C" fn(GpuHandle, &mut u32, &mut u32, &mut u32, &mut u32) -> i32;
type PciPart = extern "C" fn(GpuHandle, &mut u32) -> i32;
type GetUuid = extern "C" fn(GpuHandle, &mut DriverUuid) -> i32;
type Read = extern "C" fn(GpuHandle, &mut VoltageV1) -> i32;

#[repr(C)]
#[derive(Default)]
struct DriverUuid {
    version: u32,
    bytes: [u8; 16],
}
// PrivateVoltageStatusV1 as documented by NvAPIWrapper. Driver returns µV.
#[repr(C)]
#[derive(Default)]
struct VoltageV1 {
    version: u32,
    reserved: [u32; 9],
    uv: u32,
    tail: [u32; 8],
}
const _: () = assert!(
    size_of::<VoltageV1>() == 76
        && std::mem::offset_of!(VoltageV1, uv) == 40
        && size_of::<DriverUuid>() == 20
);

fn uuid_bytes(s: &str) -> Option<[u8; 16]> {
    let s = s.strip_prefix("GPU-")?.replace('-', "");
    let hex = s.as_bytes();
    if hex.len() != 32 || !hex.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut result = [0; 16];
    for (i, byte) in result.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(result)
}

#[cfg(windows)]
fn as_windows_guid(mut bytes: [u8; 16]) -> [u8; 16] {
    bytes[..4].reverse();
    bytes[4..6].reverse();
    bytes[6..8].reverse();
    bytes
}

// NvAPIWrapper PrivateClockBoostMasksV1, PrivateVFPCurveV1 and PrivateClockBoostLockV2.
// All ABI fields are 32-bit words. Only the first 80 curve entries are graphics.
#[repr(C)]
struct Masks {
    version: u32,
    bits: [u32; 4],
    reserved: [u32; 1542],
}
#[repr(C)]
struct Curve {
    version: u32,
    bits: [u32; 4],
    reserved: [u32; 12],
    graphics: [[u32; 7]; 80],
    tail: [u32; 1225],
}
#[repr(C)]
#[derive(Default)]
struct Locks {
    version: u32,
    reserved: u32,
    count: u32,
    domains: [[u32; 6]; 32],
}
const _: () =
    assert!(size_of::<Masks>() == 6188 && size_of::<Curve>() == 7208 && size_of::<Locks>() == 780);
type MasksFn = extern "C" fn(GpuHandle, &mut Masks) -> i32;
type CurveFn = extern "C" fn(GpuHandle, &mut Curve) -> i32;
type LocksFn = extern "C" fn(GpuHandle, &mut Locks) -> i32;

pub(crate) fn vf_status(name: &str, rc: i32) -> Result<(), String> {
    match rc {
        0 => Ok(()),
        -137 => Err(format!("{name}: administrator privileges required ({rc})")),
        _ => Err(format!("{name}: NVAPI returned {rc}")),
    }
}
pub(crate) struct Nvapi {
    pub(crate) get_table: Option<extern "C" fn(GpuHandle, &mut BoostTable) -> i32>,
    pub(crate) set_table: Option<extern "C" fn(GpuHandle, &mut BoostTable) -> i32>,
    pub(crate) curve_v3: Option<extern "C" fn(GpuHandle, &mut CurveV3) -> i32>,
    masks: Option<MasksFn>,
    curve: Option<CurveFn>,
    get_lock: Option<LocksFn>,
    set_lock: Option<LocksFn>,
    _lib: Library,
    unload: End,
    enumerate: Enumerate,
    read: Option<Read>,
    uuid: Option<GetUuid>,
    ids: Option<PciIds>,
    bus: Option<PciPart>,
    slot: Option<PciPart>,
}
#[derive(Clone, Copy)]
pub(crate) struct Rail(pub(crate) GpuHandle);
impl Nvapi {
    pub fn open() -> Result<Self, String> {
        let lib = crate::platform::nvapi_library()?;
        // SAFETY: nvapi_QueryInterface has the declared NVIDIA C ABI on x86-64.
        let query = unsafe {
            *lib.get::<Query>(b"nvapi_QueryInterface")
                .map_err(|e| e.to_string())?
        };
        macro_rules! interface {
            ($id:expr,$ty:ty) => {{
                let addr = query($id);
                if addr.is_null() {
                    None
                } else {
                    // SAFETY: this ID designates precisely the specified function ABI;
                    // the pointers are used only while lib is held by Nvapi.
                    Some(unsafe { std::mem::transmute::<*mut c_void, $ty>(addr) })
                }
            }};
        }
        let init = interface!(0x0150e828, End).ok_or("NVAPI initialization unavailable")?;
        let unload = interface!(0xd22bdd7e, End).ok_or("NVAPI unload unavailable")?;
        let enumerate = interface!(0xe5ac921f, Enumerate).ok_or("NVAPI enumeration unavailable")?;
        let read = interface!(0x465f9bcf, Read);
        let uuid = interface!(0xdc95673d, GetUuid);
        let ids = interface!(0x2ddfb66e, PciIds);
        let bus = interface!(0x1be0b8e5, PciPart);
        let slot = interface!(0x2a0a350f, PciPart);
        let masks = interface!(0x507b4b59, MasksFn);
        let curve = interface!(0x21537ad4, CurveFn);
        let get_lock = interface!(0xe440b867, LocksFn);
        let set_lock = interface!(0x39442cfb, LocksFn);
        let code = init();
        if code != 0 {
            return Err(format!("NVAPI initialization returned {code}"));
        }
        Ok(Self {
            get_table: interface!(0x23f1b133, extern "C" fn(GpuHandle, &mut BoostTable) -> i32),
            set_table: interface!(0x0733e009, extern "C" fn(GpuHandle, &mut BoostTable) -> i32),
            curve_v3: interface!(0x21537ad4, extern "C" fn(GpuHandle, &mut CurveV3) -> i32),
            masks,
            curve,
            get_lock,
            set_lock,
            _lib: lib,
            unload,
            enumerate,
            read,
            uuid,
            ids,
            bus,
            slot,
        })
    }

    pub fn bind(&self, device: &Device, topology: &[Device]) -> Result<Rail, String> {
        let mut handles = [std::ptr::null_mut(); 64];
        let mut count = 0;
        let code = (self.enumerate)(handles.as_mut_ptr(), &mut count);
        if code != 0 || count as usize > handles.len() {
            return Err(format!("NVAPI enumeration failed ({code}, count {count})"));
        }
        let uuid = device.uuid.as_deref().and_then(uuid_bytes);
        let mut legacy = Vec::new();
        for &h in &handles[..count as usize] {
            if h.is_null() {
                return Err("NVAPI returned an invalid GPU handle".into());
            }
            if let (Some(get), Some(wanted)) = (self.uuid, uuid) {
                let mut id = DriverUuid {
                    version: 0x10014,
                    ..Default::default()
                };
                if get(h, &mut id) == 0 {
                    if id.bytes == wanted {
                        return Ok(Rail(h));
                    }
                    // Windows also represents GUIDs with the first three fields in
                    // little-endian order. Corroborate that representation with PCI.
                    #[cfg(windows)]
                    if id.bytes == as_windows_guid(wanted) {
                        legacy.push(h);
                    }
                    continue;
                }
            }
            legacy.push(h);
        }
        if legacy.is_empty() {
            return Err("No matching physical GPU UUID in NVAPI".into());
        }
        // Legacy NVAPI has no PCI domain. Both inventories must identify one GPU.
        let candidates = topology
            .iter()
            .filter(|d| (d.id, d.bus, d.slot) == (device.id, device.bus, device.slot))
            .count();
        if candidates != 1 {
            return Err("Ambiguous NVML PCI identity".into());
        }
        let (Some(ids), Some(bus), Some(slot)) = (self.ids, self.bus, self.slot) else {
            return Err("NVAPI GPU identity unavailable".into());
        };
        let mut matches = Vec::new();
        for h in legacy {
            let (mut id, mut sub, mut rev, mut ext) = (0, 0, 0, 0);
            if ids(h, &mut id, &mut sub, &mut rev, &mut ext) != 0 {
                return Err("NVAPI PCI identity unavailable".into());
            }
            if id != device.id {
                continue;
            }
            let (mut b, mut s) = (0, 0);
            if bus(h, &mut b) != 0 || slot(h, &mut s) != 0 {
                return Err("NVAPI PCI address unavailable".into());
            }
            if b == device.bus && s == device.slot {
                matches.push(h);
            }
        }
        match matches.as_slice() {
            [h] => Ok(Rail(*h)),
            _ => Err("No unique NVAPI match for selected GPU".into()),
        }
    }
    pub(crate) fn vf_mask(&self, rail: Rail) -> Result<[u32; 4], String> {
        let get_masks = self.masks.ok_or("NVAPI graphics curve mask unavailable")?;
        let mut mask = Masks {
            version: 0x10000 | size_of::<Masks>() as u32,
            bits: [0; 4],
            reserved: [0; 1542],
        };
        vf_status("GetClockBoostMask", get_masks(rail.0, &mut mask))?;
        Ok(mask.bits)
    }
    pub fn vf_points(&self, rail: Rail) -> Result<Vec<VfPoint>, String> {
        let get_curve = self.curve.ok_or("NVAPI graphics curve unavailable")?;
        let mask = self.vf_mask(rail)?;
        let mut curve = Curve {
            version: 0x10000 | size_of::<Curve>() as u32,
            bits: mask,
            reserved: [0; 12],
            graphics: [[0; 7]; 80],
            tail: [0; 1225],
        };
        vf_status("GetVFPCurve", get_curve(rail.0, &mut curve))?;
        let mut points = Vec::new();
        for (i, row) in curve.graphics.iter().enumerate() {
            let bit = 1u32 << (i % 32);
            if mask[i / 32] & curve.bits[i / 32] & bit != 0
                && row[1] > 0
                && let Some(voltage_uv) = NonZeroU32::new(row[2])
            {
                points.push(VfPoint {
                    voltage_uv,
                    clock_khz: row[1],
                });
            }
        }
        points.sort_unstable();
        points.dedup();
        if points.is_empty() {
            return Err("NVAPI returned no graphics V/F points".into());
        }
        Ok(points)
    }
    pub fn vf_lock(&self, rail: Rail) -> Result<VfLock, String> {
        let get = self
            .get_lock
            .ok_or("NVAPI graphics lock readback unavailable")?;
        let mut locks = Locks {
            version: 0x20000 | size_of::<Locks>() as u32,
            ..Default::default()
        };
        vf_status("GetClockBoostLock", get(rail.0, &mut locks))?;
        let entries = locks
            .domains
            .get(..locks.count as usize)
            .ok_or("Invalid NVAPI lock count")?;
        let mut graphics = entries.iter().filter(|e| e[0] == 0);
        let entry = graphics
            .next()
            .ok_or("NVAPI did not report a graphics lock domain")?;
        if graphics.next().is_some() {
            return Err("Duplicate NVAPI graphics lock domain".into());
        }
        match entry[2] {
            0 => Ok(VfLock::Auto),
            3 => NonZeroU32::new(entry[4])
                .map(VfLock::Manual)
                .ok_or_else(|| "Invalid zero manual voltage".into()),
            mode => Err(format!("Unknown graphics lock mode {mode}")),
        }
    }
    pub fn vf_writable(&self) -> bool {
        self.set_lock.is_some()
    }
    pub(crate) fn interfaces(&self) -> crate::NvapiInterfaces {
        crate::NvapiInterfaces {
            voltage_v1: self.read.is_some(),
            clock_boost_mask_v1: self.masks.is_some(),
            vfp_curve_v1: self.curve.is_some(),
            vfp_curve_v3: self.curve_v3.is_some(),
            clock_boost_table_v2_get: self.get_table.is_some(),
            clock_boost_table_v2_set: self.set_table.is_some(),
            clock_boost_lock_v2_get: self.get_lock.is_some(),
            clock_boost_lock_v2_set: self.set_lock.is_some(),
        }
    }
    pub fn set_vf_lock(&self, rail: Rail, mode: VfLock) -> Result<(), String> {
        let set = self
            .set_lock
            .ok_or("NVAPI graphics lock setter unavailable")?;
        let mut b = Locks {
            version: 0x20000 | size_of::<Locks>() as u32,
            count: 1,
            ..Default::default()
        };
        // Domain 0 is graphics. Other domains are omitted from this write.
        if let VfLock::Manual(uv) = mode {
            b.domains[0][2] = 3;
            b.domains[0][4] = uv.get();
        }
        vf_status("SetClockBoostLock", set(rail.0, &mut b))
    }
    pub fn millivolts(&self, rail: Rail) -> Result<f64, String> {
        let mut data = VoltageV1 {
            version: 0x1004c,
            ..Default::default()
        };
        let read = self.read.ok_or("NVAPI voltage interface unavailable")?;
        let code = read(rail.0, &mut data);
        if code != 0 {
            return Err(format!("NVAPI voltage query returned {code}"));
        }
        if data.uv == 0 {
            return Err("NVAPI reported zero".into());
        }
        Ok(f64::from(data.uv) / 1000.)
    }
}
impl Drop for Nvapi {
    fn drop(&mut self) {
        (self.unload)();
    }
}
