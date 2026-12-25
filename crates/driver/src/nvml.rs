// SPDX-License-Identifier: GPL-3.0-or-later
//! Private bindings to the C ABI in NVIDIA's nvml.h.
use crate::Offset;
use libloading::Library;
use std::ffi::{CStr, c_char, c_void};

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Handle(*mut c_void);

#[repr(C)]
#[derive(Default)]
struct Pci {
    legacy: [u8; 16],
    domain: u32,
    bus: u32,
    slot: u32,
    id: u32,
    subsystem: u32,
    address: [u8; 32],
}
#[repr(C)]
#[derive(Default)]
struct Vf {
    version: u32,
    domain: i32,
    pstate: i32,
    current: i32,
    min: i32,
    max: i32,
}
#[repr(C)]
#[derive(Default)]
struct Utilization {
    gpu: u32,
    memory: u32,
}
const _: () =
    assert!(size_of::<Pci>() == 68 && size_of::<Vf>() == 24 && size_of::<Utilization>() == 8);
impl Vf {
    fn p0(domain: i32) -> Self {
        Self {
            version: (1 << 24) | size_of::<Self>() as u32,
            domain,
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Device {
    pub index: u32,
    pub h: Handle,
    pub pci: String,
    pub id: u32,
    pub bus: u32,
    pub slot: u32,
    pub uuid: Option<String>,
    pub model: String,
}
pub(crate) const SUPPORTED_CMP_HX: &[(u32, &str)] = &[
    (0x2189_10de, "CMP 30HX"),
    (0x1f0b_10de, "CMP 40HX"),
    (0x1f06_10de, "RTX 2060 Super"),
    (0x1f07_10de, "RTX 2070"),
    (0x1e09_10de, "CMP 50HX"),
    (0x248a_10de, "CMP 70HX"),
    (0x220d_10de, "CMP 90HX"),
    (0x2082_10de, "CMP 170HX"),
    (0x20c2_10de, "CMP 170HX"),
];
pub fn cmp_model_name(pci_device_id: u32) -> Option<&'static str> {
    SUPPORTED_CMP_HX
        .iter()
        .find_map(|&(id, name)| (id == pci_device_id).then_some(name))
}
pub fn format_pci_id(pci_device_id: u32) -> String {
    format!("{:04x}:{:04x}", pci_device_id & 0xffff, pci_device_id >> 16)
}
pub(crate) const CORE: i32 = 0;
pub(crate) const MEM: i32 = 2;

#[derive(Debug)]
pub(crate) struct Error {
    pub code: i32,
    message: String,
}
impl From<Error> for String {
    fn from(e: Error) -> Self {
        e.message
    }
}
type Call<T> = Result<T, Error>;
pub(crate) fn optional<T>(result: Call<T>) -> Call<Option<T>> {
    match result {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.code == 3 || e.code == 13 => Ok(None),
        Err(e) => Err(e),
    }
}
fn unavailable(name: &str) -> Error {
    Error {
        code: 13,
        message: format!("{name}: function unavailable"),
    }
}
fn bytes_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.split(|&v| v == 0).next().unwrap_or_default()).into_owned()
}

type Simple = extern "C" fn() -> i32;
type Scalar = extern "C" fn(Handle, &mut u32) -> i32;
type Signed = extern "C" fn(Handle, &mut i32) -> i32;
type Pair = extern "C" fn(Handle, &mut i32, &mut i32) -> i32;
type VFunc = extern "C" fn(Handle, &mut Vf) -> i32;
type SetI = extern "C" fn(Handle, i32) -> i32;

// Each declaration pairs one NVML export with its nvml.h prototype. Function
// pointers are private and cannot outlive the owning Nvml session/library.
macro_rules! exports {
    ($($field:ident : $ty:ty => $symbol:literal),* $(,)?) => {
        struct Exports { $( $field: Option<$ty>, )* }
        impl Exports {
            fn load(lib:&Library)->Self{
                Self { $( $field: {
                    // SAFETY: the literal names the C function of exactly this ABI.
                    unsafe { lib.get::<$ty>($symbol.as_bytes()).ok().map(|s| *s) }
                }, )* }
            }
        }
    };
}
exports! {
    init:Simple=>"nvmlInit_v2", shutdown:Simple=>"nvmlShutdown",
    error:extern "C" fn(i32)->*const c_char=>"nvmlErrorString",
    version:extern "C" fn(*mut u8,u32)->i32=>"nvmlSystemGetDriverVersion",
    count:extern "C" fn(&mut u32)->i32=>"nvmlDeviceGetCount_v2",
    handle:extern "C" fn(u32,&mut Handle)->i32=>"nvmlDeviceGetHandleByIndex_v2",
    name:extern "C" fn(Handle,*mut u8,u32)->i32=>"nvmlDeviceGetName",
    pci:extern "C" fn(Handle,&mut Pci)->i32=>"nvmlDeviceGetPciInfo_v3",
    uuid:extern "C" fn(Handle,*mut u8,u32)->i32=>"nvmlDeviceGetUUID",
    state:Scalar=>"nvmlDeviceGetPerformanceState", power:Scalar=>"nvmlDeviceGetPowerUsage",
    limit:Scalar=>"nvmlDeviceGetPowerManagementLimit", factory:Scalar=>"nvmlDeviceGetPowerManagementDefaultLimit",
    bounds:extern "C" fn(Handle,&mut u32,&mut u32)->i32=>"nvmlDeviceGetPowerManagementLimitConstraints",
    temperature:extern "C" fn(Handle,u32,&mut u32)->i32=>"nvmlDeviceGetTemperature",
    fan_speed:Scalar=>"nvmlDeviceGetFanSpeed",
    utilization:extern "C" fn(Handle,&mut Utilization)->i32=>"nvmlDeviceGetUtilizationRates",
    clocks_event_reasons:extern "C" fn(Handle,&mut u64)->i32=>"nvmlDeviceGetCurrentClocksEventReasons",
    clocks_throttle_reasons:extern "C" fn(Handle,&mut u64)->i32=>"nvmlDeviceGetCurrentClocksThrottleReasons",
    clocks:extern "C" fn(Handle,i32,&mut u32)->i32=>"nvmlDeviceGetClockInfo",
    memory_steps:extern "C" fn(Handle,&mut u32,*mut u32)->i32=>"nvmlDeviceGetSupportedMemoryClocks",
    graphics_steps:extern "C" fn(Handle,u32,&mut u32,*mut u32)->i32=>"nvmlDeviceGetSupportedGraphicsClocks",
    vf:VFunc=>"nvmlDeviceGetClockOffsets", set_vf:VFunc=>"nvmlDeviceSetClockOffsets",
    core_current:Signed=>"nvmlDeviceGetGpcClkVfOffset", mem_current:Signed=>"nvmlDeviceGetMemClkVfOffset",
    core_range:Pair=>"nvmlDeviceGetGpcClkMinMaxVfOffset", mem_range:Pair=>"nvmlDeviceGetMemClkMinMaxVfOffset",
    core_set:SetI=>"nvmlDeviceSetGpcClkVfOffset", mem_set:SetI=>"nvmlDeviceSetMemClkVfOffset",
    set_power:extern "C" fn(Handle,u32)->i32=>"nvmlDeviceSetPowerManagementLimit",
    lock:extern "C" fn(Handle,u32,u32)->i32=>"nvmlDeviceSetGpuLockedClocks",
    unlock:extern "C" fn(Handle)->i32=>"nvmlDeviceResetGpuLockedClocks",
}

pub(crate) struct Nvml {
    api: Exports,
    _lib: Library,
}
#[derive(Clone, Copy)]
pub(crate) enum Metric {
    State,
    Power,
    Limit,
    Factory,
}
#[derive(Clone, Copy, Debug)]
pub(crate) struct OffsetSpec {
    pub modern: bool,
    pub min: i32,
    pub max: i32,
}
impl Nvml {
    pub fn open() -> Result<Self, String> {
        let lib = crate::platform::nvml_library()?;
        let api = Exports::load(&lib);
        let init = api.init.ok_or("NVML initialization function missing")?;
        api.shutdown.ok_or("NVML shutdown function missing")?;
        let code = init();
        if code != 0 {
            return Err(format!(
                "NVML initialization failed ({code}). Check the NVIDIA driver and device access."
            ));
        }
        Ok(Self { api, _lib: lib })
    }
    fn check(&self, op: &str, code: i32) -> Call<()> {
        if code == 0 {
            return Ok(());
        }
        let msg = self
            .api
            .error
            .and_then(|f| {
                let p = f(code);
                if p.is_null() {
                    None
                } else {
                    // SAFETY: nvmlErrorString returns a static NUL-terminated C string.
                    Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
                }
            })
            .unwrap_or_else(|| format!("driver error {code}"));
        Err(Error {
            code,
            message: format!("{op}: {msg} ({code})"),
        })
    }
    pub fn driver_version(&self) -> Call<String> {
        let get = self
            .api
            .version
            .ok_or_else(|| unavailable("driver version"))?;
        let mut buf = [0; 96];
        self.check("driver version", get(buf.as_mut_ptr(), buf.len() as u32))?;
        Ok(bytes_text(&buf))
    }
    pub fn enumerate(&self) -> Call<Vec<Device>> {
        self.enumerate_filtered(false)
    }
    pub fn enumerate_all(&self) -> Call<Vec<Device>> {
        self.enumerate_filtered(true)
    }
    fn enumerate_filtered(&self, include_unsupported: bool) -> Call<Vec<Device>> {
        let mut count = 0;
        self.check(
            "GPU count",
            self.api.count.ok_or_else(|| unavailable("GPU count"))?(&mut count),
        )?;
        let mut out = Vec::new();
        for index in 0..count {
            let mut h = Handle(std::ptr::null_mut());
            self.check(
                "device handle",
                self.api
                    .handle
                    .ok_or_else(|| unavailable("device handle"))?(index, &mut h),
            )?;
            if h.0.is_null() {
                return Err(unavailable("null device handle"));
            }
            let mut info = Pci::default();
            self.check(
                "PCI information",
                self.api.pci.ok_or_else(|| unavailable("PCI information"))?(h, &mut info),
            )?;
            let model = match cmp_model_name(info.id) {
                Some(name) => name.to_owned(),
                None if include_unsupported => {
                    let mut buf = [0u8; 96];
                    if let Some(f) = self.api.name
                        && f(h, buf.as_mut_ptr(), buf.len() as u32) == 0
                    {
                        bytes_text(&buf)
                    } else {
                        format!("NVIDIA GPU ({})", format_pci_id(info.id))
                    }
                }
                None => continue,
            };
            let mut uuid = [0; 96];
            let uuid = if let Some(f) = self.api.uuid {
                optional(self.check("GPU UUID", f(h, uuid.as_mut_ptr(), uuid.len() as u32)))?
                    .map(|()| bytes_text(&uuid))
            } else {
                None
            };
            out.push(Device {
                index,
                h,
                pci: bytes_text(&info.address),
                id: info.id,
                bus: info.bus,
                slot: info.slot,
                uuid,
                model,
            });
        }
        Ok(out)
    }
    pub fn scalar(&self, h: Handle, m: Metric) -> Call<u32> {
        let (f, name) = match m {
            Metric::State => (self.api.state, "P-state"),
            Metric::Power => (self.api.power, "power draw"),
            Metric::Limit => (self.api.limit, "power limit"),
            Metric::Factory => (self.api.factory, "factory power limit"),
        };
        let mut v = 0;
        self.check(name, f.ok_or_else(|| unavailable(name))?(h, &mut v))?;
        Ok(v)
    }
    pub fn clock(&self, h: Handle, domain: i32) -> Call<u32> {
        let mut v = 0;
        self.check(
            "clock",
            self.api.clocks.ok_or_else(|| unavailable("clock"))?(h, domain, &mut v),
        )?;
        Ok(v)
    }
    pub fn temperature(&self, h: Handle) -> Option<u32> {
        let mut celsius = 0;
        (self.api.temperature?(h, 0, &mut celsius) == 0).then_some(celsius)
    }
    pub fn fan_speed(&self, h: Handle) -> Option<u32> {
        let mut percent = 0;
        (self.api.fan_speed?(h, &mut percent) == 0).then_some(percent)
    }
    pub fn utilization(&self, h: Handle) -> Option<(u32, u32)> {
        let mut rates = Utilization::default();
        (self.api.utilization?(h, &mut rates) == 0).then_some((rates.gpu, rates.memory))
    }
    pub fn throttle_reasons(&self, h: Handle) -> Option<u64> {
        let f = self
            .api
            .clocks_event_reasons
            .or(self.api.clocks_throttle_reasons)?;
        let mut reasons = 0;
        (f(h, &mut reasons) == 0).then_some(reasons)
    }
    pub fn power_bounds(&self, h: Handle) -> Call<[i32; 2]> {
        let (mut lo, mut hi) = (0, 0);
        self.check(
            "power range",
            self.api.bounds.ok_or_else(|| unavailable("power range"))?(h, &mut lo, &mut hi),
        )?;
        Ok([
            i32::try_from(lo).map_err(|_| unavailable("power range overflow"))?,
            i32::try_from(hi).map_err(|_| unavailable("power range overflow"))?,
        ])
    }
    fn steps(&self, mut query: impl FnMut(&mut u32, *mut u32) -> i32) -> Call<Vec<u32>> {
        let mut n = 0;
        let code = query(&mut n, std::ptr::null_mut());
        if code != 7 {
            self.check("supported clocks", code)?;
        }
        for _ in 0..3 {
            if n == 0 {
                return Ok(vec![]);
            }
            if n > 65536 {
                return Err(unavailable("invalid supported clock count"));
            }
            let mut values = vec![0; n as usize];
            let code = query(&mut n, values.as_mut_ptr());
            if code == 7 {
                continue;
            }
            self.check("supported clocks", code)?;
            if n as usize > values.len() {
                return Err(unavailable("inconsistent supported clock count"));
            }
            values.truncate(n as usize);
            return Ok(values);
        }
        Err(unavailable("changing supported clock count"))
    }
    pub fn clock_bounds(&self, h: Handle) -> Call<Option<[i32; 2]>> {
        let memory = self
            .api
            .memory_steps
            .ok_or_else(|| unavailable("memory clocks"))?;
        let graphics = self
            .api
            .graphics_steps
            .ok_or_else(|| unavailable("graphics clocks"))?;
        let mut bounds: Option<[i32; 2]> = None;
        for m in self.steps(|n, p| memory(h, n, p))? {
            for v in self.steps(|n, p| graphics(h, m, n, p))? {
                let v = i32::try_from(v).map_err(|_| unavailable("clock overflow"))?;
                bounds = Some(bounds.map_or([v, v], |[lo, hi]| [lo.min(v), hi.max(v)]));
            }
        }
        Ok(bounds)
    }
    fn vf(&self, h: Handle, domain: i32) -> Call<Vf> {
        let f = self.api.vf.ok_or_else(|| unavailable("clock offsets"))?;
        let mut v = Vf::p0(domain);
        self.check("get clock offsets", f(h, &mut v))?;
        Ok(v)
    }
    pub fn offset_spec(&self, h: Handle, domain: i32) -> Call<OffsetSpec> {
        if let Some(v) = optional(self.vf(h, domain))? {
            return Ok(OffsetSpec {
                modern: true,
                min: v.min,
                max: v.max,
            });
        }
        let f = if domain == CORE {
            self.api.core_range
        } else {
            self.api.mem_range
        }
        .ok_or_else(|| unavailable("legacy VF limits"))?;
        let (mut min, mut max) = (0, 0);
        self.check("legacy VF limits", f(h, &mut min, &mut max))?;
        Ok(OffsetSpec {
            modern: false,
            min,
            max,
        })
    }
    pub fn offset(&self, h: Handle, domain: i32, spec: OffsetSpec) -> Call<Offset> {
        let current = if spec.modern {
            self.vf(h, domain)?.current
        } else {
            let f = if domain == CORE {
                self.api.core_current
            } else {
                self.api.mem_current
            }
            .ok_or_else(|| unavailable("legacy VF offset"))?;
            let mut value = 0;
            self.check("legacy VF offset", f(h, &mut value))?;
            value
        };
        Ok(Offset {
            current,
            minimum: spec.min,
            maximum: spec.max,
        })
    }
    pub fn set_offset(&self, h: Handle, domain: i32, spec: OffsetSpec, value: i32) -> Call<()> {
        if spec.modern {
            let mut v = Vf::p0(domain);
            v.current = value;
            self.check(
                "set VF offset",
                self.api
                    .set_vf
                    .ok_or_else(|| unavailable("set VF offset"))?(h, &mut v),
            )
        } else {
            let f = if domain == CORE {
                self.api.core_set
            } else {
                self.api.mem_set
            }
            .ok_or_else(|| unavailable("set legacy offset"))?;
            self.check("set legacy offset", f(h, value))
        }
    }
    pub fn set_limit(&self, h: Handle, mw: u32) -> Call<()> {
        self.check(
            "set power limit",
            self.api
                .set_power
                .ok_or_else(|| unavailable("set power limit"))?(h, mw),
        )
    }
    pub fn lock(&self, h: Handle, lo: u32, hi: u32) -> Call<()> {
        self.check(
            "lock clocks",
            self.api.lock.ok_or_else(|| unavailable("lock clocks"))?(h, lo, hi),
        )
    }
    pub fn unlock(&self, h: Handle) -> Call<()> {
        self.check(
            "release clock lock",
            self.api
                .unlock
                .ok_or_else(|| unavailable("release clock lock"))?(h),
        )
    }
}
impl Drop for Nvml {
    fn drop(&mut self) {
        if let Some(f) = self.api.shutdown {
            f();
        }
    }
}
