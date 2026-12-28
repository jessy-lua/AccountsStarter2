//! Detection of the physical graphics card that CS2 will render on.
//!
//! CS2 (Source 2 / DXGI) compares the `VendorID` and `DeviceID` stored in
//! `cs2_video.txt` (decimal numbers, e.g. `4318` = `0x10DE` NVIDIA and `7687`
//! = `0x1E07`) against the adapter it renders with. When they do not match,
//! CS2 runs auto-configuration and resets all video settings.
//!
//! Machines that run several Steam/CS2 instances often also have an Intel or
//! AMD integrated GPU, a virtual monitor (`Meta Virtual Monitor`, Parsec,
//! spacedesk, IddCx drivers at `ROOT\DISPLAY\...`) or a software rasterizer
//! (`Microsoft Basic Render Driver`) installed. Picking any of those puts a
//! wrong `VendorID`/`DeviceID` into `cs2_video.txt`.
//!
//! [`find_primary_gpu`] therefore combines three in-process Win32 views (no
//! helper processes, PowerShell or WMI):
//!
//! 1. **SetupAPI / CfgMgr32** (`GUID_DEVCLASS_DISPLAY`, present devices):
//!    gives the PnP Device Instance ID (`PCI\VEN_10DE&DEV_1E07...`) and the
//!    device's problem code (must be `0`, i.e. working properly — the
//!    "status: 0" of Device Manager). Non-PCI instance IDs (`ROOT\...`,
//!    `SWD\...`, USB adapters) are virtual/indirect displays and are ignored.
//! 2. **DXGI** (`IDXGIFactory1::EnumAdapters1`): gives the exact decimal
//!    `VendorId` / `DeviceId` CS2's DXGI sees, dedicated video memory, flags
//!    (`DXGI_ADAPTER_FLAG_SOFTWARE` excludes WARP / Basic Render Driver) and
//!    which outputs are attached to the desktop.
//! 3. **GDI + DisplayConfig** (`EnumDisplayDevicesW`, `QueryDisplayConfig`
//!    with `QDC_ONLY_ACTIVE_PATHS`): tells which physical adapter (by `LUID`
//!    and normalized PnP instance ID) actually drives the active displays of
//!    the Windows desktop.
//!
//! Candidates are scored so that a working PCI graphics card that drives the
//! active display, has dedicated video memory (discrete rather than integrated)
//! and is first in DXGI order wins. If nothing matches cleanly, deterministic
//! fallbacks are tried; only when the machine exposes no hardware graphics
//! adapter at all does detection fail (never silently writing wrong IDs).

use std::collections::HashSet;

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_Status, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
    SetupDiGetClassDevsW, SetupDiGetDeviceInstanceIdW, SetupDiGetDevicePropertyW, CM_DEVNODE_STATUS_FLAGS,
    CM_PROB, GUID_DEVCLASS_DISPLAY, HDEVINFO, SP_DEVINFO_DATA, DIGCF_PRESENT,
};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_ADAPTER_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME, DISPLAYCONFIG_MODE_INFO,
    DISPLAYCONFIG_PATH_INFO, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Devices::Properties::{
    DEVPROPTYPE, DEVPKEY_Device_DeviceDesc, DEVPKEY_Device_HardwareIds, DEVPKEY_Device_ProblemCode,
};
use windows::Win32::Foundation::{DEVPROPKEY, LUID};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayDevicesW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICE_MIRRORING_DRIVER,
    DISPLAY_DEVICE_RDPUDD, DISPLAY_DEVICE_REMOTE,
};

/// The physical GPU CS2 will run on. `vendor_id` and `device_id` are the
/// decimal values CS2 expects in `cs2_video.txt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuInfo {
    pub vendor_id: u32,
    pub device_id: u32,
    pub name: String,
    pub instance_id: String,
}

/// Detects the primary physical GPU of this machine.
pub fn find_primary_gpu() -> Result<GpuInfo, String> {
    let pnp = enumerate_pnp_adapters();
    let dxgi = enumerate_dxgi_adapters()?;
    let active = enumerate_active_paths();
    let gdi = enumerate_gdi_displays();

    let (gpu, trace) = select_gpu(&pnp, &dxgi, &active, &gdi)?;

    for line in &trace {
        crate::logging::debug(format!("gpu: {line}"));
    }
    crate::logging::info(format!(
        "gpu selected: {} — VendorID {} (0x{:04X}), DeviceID {} (0x{:04X}), instance {} (out of {} PnP, {} DXGI adapters)",
        gpu.name,
        gpu.vendor_id,
        gpu.vendor_id,
        gpu.device_id,
        gpu.device_id,
        if gpu.instance_id.is_empty() { "<none>" } else { &gpu.instance_id },
        pnp.len(),
        dxgi.len()
    ));

    Ok(gpu)
}

// ---------------------------------------------------------------------------
// Pure selection logic (unit-testable without touching hardware)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PnpAdapter {
    instance_id: String,
    description: String,
    problem_code: u32,
    pci_ids: Option<(u32, u32)>,
}

impl PnpAdapter {
    fn is_pci(&self) -> bool {
        self.instance_id.to_ascii_uppercase().starts_with("PCI\\") && self.pci_ids.is_some()
    }
}

#[derive(Debug, Clone)]
struct DxgiAdapterInfo {
    index: u32,
    vendor_id: u32,
    device_id: u32,
    description: String,
    dedicated_vram: u64,
    is_software: bool,
    luid: u64,
    has_desktop_output: bool,
    output_names: Vec<String>,
}

#[derive(Debug, Clone)]
struct ActivePathInfo {
    luid: u64,
    pnp_instance_id: String,
}

#[derive(Debug, Clone)]
struct GdiAdapterInfo {
    name: String,
    is_active: bool,
}

struct SelectContext {
    active_luids: HashSet<u64>,
    active_pnp_ids: HashSet<String>,
    active_gdi_names: HashSet<String>,
}

impl SelectContext {
    fn new(active: &[ActivePathInfo], gdi: &[GdiAdapterInfo]) -> Self {
        Self {
            active_luids: active.iter().map(|a| a.luid).collect(),
            active_pnp_ids: active
                .iter()
                .filter(|a| !a.pnp_instance_id.is_empty())
                .map(|a| a.pnp_instance_id.to_ascii_uppercase())
                .collect(),
            active_gdi_names: gdi
                .iter()
                .filter(|g| g.is_active)
                .map(|g| g.name.to_ascii_uppercase())
                .collect(),
        }
    }

    fn score_dxgi(&self, d: &DxgiAdapterInfo, pnp_id_upper: Option<&str>) -> i64 {
        let mut score = 0;
        let luid_active = self.active_luids.contains(&d.luid);
        let pnp_active = pnp_id_upper
            .map(|id| self.active_pnp_ids.contains(id))
            .unwrap_or(false);
        if luid_active || pnp_active {
            score += 10_000;
        }
        let gdi_match = d
            .output_names
            .iter()
            .any(|n| self.active_gdi_names.contains(&n.to_ascii_uppercase()));
        if d.has_desktop_output || gdi_match {
            score += 5_000;
        }
        // Dedicated VRAM separates discrete cards (several GB) from typical
        // integrated graphics (UMA / small stolen memory of 128-512 MB).
        const GIB: u64 = 1024 * 1024 * 1024;
        if d.dedicated_vram >= 2 * GIB {
            score += 2_000;
        } else if d.dedicated_vram >= GIB {
            score += 1_000;
        }
        if d.index == 0 {
            score += 1_000;
        }
        score
    }
}

struct Candidate {
    score: i64,
    vram: u64,
    index: u32,
    gpu: GpuInfo,
}

fn best_candidate(candidates: Vec<Candidate>) -> Option<Candidate> {
    candidates.into_iter().max_by(|a, b| {
        a.score
            .cmp(&b.score)
            .then(a.vram.cmp(&b.vram))
            .then(b.index.cmp(&a.index))
    })
}

/// Picks the GPU from already-collected adapter lists and returns it along
/// with human-readable trace lines explaining the decision.
fn select_gpu(
    pnp: &[PnpAdapter],
    dxgi: &[DxgiAdapterInfo],
    active: &[ActivePathInfo],
    gdi: &[GdiAdapterInfo],
) -> Result<(GpuInfo, Vec<String>), String> {
    let ctx = SelectContext::new(active, gdi);
    let mut trace = Vec::new();

    let score_pnp = |p: &PnpAdapter| -> Option<Candidate> {
        if !p.is_pci() {
            return None;
        }
        let (ven, dev) = p.pci_ids?;
        let matching: Vec<&DxgiAdapterInfo> = dxgi
            .iter()
            .filter(|d| !d.is_software && d.vendor_id == ven && d.device_id == dev)
            .collect();
        if matching.is_empty() {
            return None;
        }
        let pnp_id_upper = p.instance_id.to_ascii_uppercase();
        let best_d = matching
            .into_iter()
            .max_by(|a, b| {
                ctx.score_dxgi(a, Some(&pnp_id_upper))
                    .cmp(&ctx.score_dxgi(b, Some(&pnp_id_upper)))
                    .then(a.dedicated_vram.cmp(&b.dedicated_vram))
                    .then(b.index.cmp(&a.index))
            })
            .unwrap();
        let score = ctx.score_dxgi(best_d, Some(&pnp_id_upper));
        let name = if !p.description.trim().is_empty() {
            p.description.clone()
        } else {
            best_d.description.clone()
        };
        Some(Candidate {
            score,
            vram: best_d.dedicated_vram,
            index: best_d.index,
            gpu: GpuInfo {
                vendor_id: best_d.vendor_id,
                device_id: best_d.device_id,
                name,
                instance_id: p.instance_id.clone(),
            },
        })
    };

    // Pass 1: PCI display adapters that work properly (problem code 0) and
    // are visible to DXGI as non-software adapters.
    let mut pass1 = Vec::new();
    for p in pnp {
        if !p.is_pci() {
            trace.push(format!(
                "skip PnP '{}' ({}): not a PCI adapter (virtual/indirect display)",
                p.instance_id, p.description
            ));
            continue;
        }
        if p.problem_code != 0 {
            continue;
        }
        match score_pnp(p) {
            Some(c) => {
                trace.push(format!(
                    "candidate {}: score {}, problem=0, vram={} MiB",
                    c.gpu.instance_id,
                    c.score,
                    c.vram / (1024 * 1024)
                ));
                pass1.push(c);
            }
            None => trace.push(format!(
                "skip PnP '{}' ({}): no matching hardware DXGI adapter",
                p.instance_id, p.description
            )),
        }
    }
    if let Some(best) = best_candidate(pass1) {
        return Ok((best.gpu, trace));
    }

    // Pass 2: PCI adapters regardless of problem code (e.g. an odd PnP state
    // while DXGI still exposes the hardware adapter).
    trace.push("no PCI adapter with problem code 0 matched; retrying PCI adapters regardless of problem code".to_string());
    let mut pass2 = Vec::new();
    for p in pnp.iter().filter(|p| p.is_pci()) {
        if let Some(c) = score_pnp(p) {
            trace.push(format!(
                "candidate (any problem code) {}: score {}, problem={}",
                c.gpu.instance_id, c.score, p.problem_code
            ));
            pass2.push(c);
        }
    }
    if let Some(best) = best_candidate(pass2) {
        return Ok((best.gpu, trace));
    }

    // Pass 3: non-software DXGI adapters directly (non-PCI buses such as USB
    // graphics or virtual machine display adapters that are the system display).
    trace.push("no PCI candidate matched; falling back to non-software DXGI adapters".to_string());
    let mut pass3 = Vec::new();
    for d in dxgi.iter().filter(|d| !d.is_software) {
        let score = ctx.score_dxgi(d, None);
        let instance_id = pnp
            .iter()
            .find(|p| p.pci_ids == Some((d.vendor_id, d.device_id)))
            .map(|p| p.instance_id.clone())
            .unwrap_or_default();
        trace.push(format!(
            "candidate DXGI[{}] '{}' (ven=0x{:04X} dev=0x{:04X}): score {}",
            d.index, d.description, d.vendor_id, d.device_id, score
        ));
        pass3.push(Candidate {
            score,
            vram: d.dedicated_vram,
            index: d.index,
            gpu: GpuInfo {
                vendor_id: d.vendor_id,
                device_id: d.device_id,
                name: d.description.clone(),
                instance_id,
            },
        });
    }
    if let Some(best) = best_candidate(pass3) {
        return Ok((best.gpu, trace));
    }

    let pnp_summary = pnp
        .iter()
        .map(|p| format!("{} [{}] (problem={})", p.instance_id, p.description, p.problem_code))
        .collect::<Vec<_>>()
        .join("; ");
    let dxgi_summary = dxgi
        .iter()
        .map(|d| {
            format!(
                "DXGI[{}] {} (ven=0x{:04X} dev=0x{:04X}, software={})",
                d.index, d.description, d.vendor_id, d.device_id, d.is_software
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    Err(format!(
        "could not find a hardware graphics adapter for CS2 (PnP: {}; DXGI: {dxgi_summary}). Low video settings were not written so existing settings are not reset.",
        if pnp_summary.is_empty() { "none" } else { &pnp_summary }
    ))
}

/// Extracts `(vendor, device)` hex IDs from strings like
/// `PCI\VEN_10DE&DEV_1E07&SUBSYS_12FA10DE&REV_A1\...` or `pci\ven_10de&dev_1e07`.
fn parse_pci_ven_dev(text: &str) -> Option<(u32, u32)> {
    fn hex_after(text: &str, tag: &str) -> Option<u32> {
        let upper = text.to_ascii_uppercase();
        let pos = upper.find(tag)?;
        let hex = text.get(pos + tag.len()..pos + tag.len() + 4)?;
        if hex.len() != 4 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        // The token after the 4 hex digits must not itself be hex.
        if let Some(next) = text[pos + tag.len() + 4..].chars().next() {
            if next.is_ascii_hexdigit() {
                return None;
            }
        }
        u32::from_str_radix(hex, 16).ok()
    }
    Some((hex_after(text, "VEN_")?, hex_after(text, "DEV_")?))
}

/// Converts a DisplayConfig adapter device path such as
/// `\\?\PCI#VEN_10DE&DEV_1E07&SUBSYS_...#4&38cdda95&0&0008#{5b45201d-...}`
/// into the uppercase PnP instance ID form
/// `PCI\VEN_10DE&DEV_1E07&SUBSYS_...\4&38CDDA95&0&0008`.
fn normalize_display_path(path: &str) -> Option<String> {
    let upper = path.to_ascii_uppercase();
    let start = upper.find("PCI#")?;
    let rest = &path[start..];
    let rest = match rest.find("#{") {
        Some(i) => &rest[..i],
        None => rest,
    };
    let normalized = rest.replace('#', "\\").to_ascii_uppercase();
    if normalized.starts_with("PCI\\VEN_") {
        Some(normalized)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Win32 enumeration (all in-process)
// ---------------------------------------------------------------------------

fn wide_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn luid_to_u64(l: LUID) -> u64 {
    ((l.HighPart as u32 as u64) << 32) | (l.LowPart as u64)
}

struct DeviceInfoSet(HDEVINFO);

impl Drop for DeviceInfoSet {
    fn drop(&mut self) {
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

fn devprop_string(
    set: HDEVINFO,
    info: *const SP_DEVINFO_DATA,
    key: &DEVPROPKEY,
) -> Option<String> {
    unsafe {
        let mut buf = vec![0u16; 2048];
        let mut ty = DEVPROPTYPE(0);
        let mut required = 0u32;
        let bytes = std::slice::from_raw_parts_mut(
            buf.as_mut_ptr() as *mut u8,
            buf.len() * std::mem::size_of::<u16>(),
        );
        SetupDiGetDevicePropertyW(set, info, key, &mut ty, Some(bytes), Some(&mut required), 0)
            .ok()?;
        Some(wide_to_string(&buf))
    }
}

fn devprop_hardware_ids(
    set: HDEVINFO,
    info: *const SP_DEVINFO_DATA,
) -> Vec<String> {
    unsafe {
        let mut buf = vec![0u16; 4096];
        let mut ty = DEVPROPTYPE(0);
        let mut required = 0u32;
        let bytes = std::slice::from_raw_parts_mut(
            buf.as_mut_ptr() as *mut u8,
            buf.len() * std::mem::size_of::<u16>(),
        );
        if SetupDiGetDevicePropertyW(
            set,
            info,
            &DEVPKEY_Device_HardwareIds,
            &mut ty,
            Some(bytes),
            Some(&mut required),
            0,
        )
        .is_err()
        {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut cur = 0usize;
        while cur < buf.len() {
            let end = buf[cur..].iter().position(|&c| c == 0).unwrap_or(buf.len() - cur);
            if end == 0 {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[cur..cur + end]));
            cur += end + 1;
        }
        out
    }
}

fn devprop_problem_code(
    set: HDEVINFO,
    info: *const SP_DEVINFO_DATA,
    dev_inst: u32,
) -> u32 {
    unsafe {
        let mut code = 0u32;
        let mut ty = DEVPROPTYPE(0);
        let bytes = std::slice::from_raw_parts_mut(
            &mut code as *mut u32 as *mut u8,
            std::mem::size_of::<u32>(),
        );
        if SetupDiGetDevicePropertyW(
            set,
            info,
            &DEVPKEY_Device_ProblemCode,
            &mut ty,
            Some(bytes),
            None,
            0,
        )
        .is_ok()
        {
            return code;
        }

        let mut status = CM_DEVNODE_STATUS_FLAGS(0);
        let mut prob = CM_PROB(0);
        if CM_Get_DevNode_Status(&mut status, &mut prob, dev_inst, 0).0 == 0 {
            return prob.0 as u32;
        }
        u32::MAX
    }
}

fn enumerate_pnp_adapters() -> Vec<PnpAdapter> {
    let mut out = Vec::new();
    unsafe {
        let set = match SetupDiGetClassDevsW(
            Some(&GUID_DEVCLASS_DISPLAY),
            None,
            None,
            DIGCF_PRESENT,
        ) {
            Ok(h) => h,
            Err(e) => {
                crate::logging::warn(format!("gpu: SetupDiGetClassDevsW failed: {e}"));
                return out;
            }
        };
        let _set = DeviceInfoSet(set);
        let mut index = 0u32;
        loop {
            let mut info = SP_DEVINFO_DATA::default();
            info.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
            if SetupDiEnumDeviceInfo(set, index, &mut info).is_err() {
                break;
            }
            index += 1;

            let mut id_buf = [0u16; 512];
            let instance_id = if SetupDiGetDeviceInstanceIdW(
                set,
                &info,
                Some(&mut id_buf),
                None,
            )
            .is_ok()
            {
                wide_to_string(&id_buf)
            } else {
                String::new()
            };

            let description = devprop_string(set, &info, &DEVPKEY_Device_DeviceDesc)
                .unwrap_or_default();
            let hwids = devprop_hardware_ids(set, &info);
            let problem_code = devprop_problem_code(set, &info, info.DevInst);
            let pci_ids = parse_pci_ven_dev(&instance_id)
                .or_else(|| hwids.iter().find_map(|h| parse_pci_ven_dev(h)));

            out.push(PnpAdapter {
                instance_id,
                description,
                problem_code,
                pci_ids,
            });
        }
    }
    out
}

fn enumerate_dxgi_adapters() -> Result<Vec<DxgiAdapterInfo>, String> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()
            .map_err(|e| format!("CreateDXGIFactory1 failed: {e}"))?;
        let mut out = Vec::new();
        let mut index = 0u32;
        loop {
            let adapter = match factory.EnumAdapters1(index) {
                Ok(a) => a,
                Err(_) => break,
            };
            let desc = adapter
                .GetDesc1()
                .map_err(|e| format!("IDXGIAdapter1::GetDesc1 failed: {e}"))?;

            let mut has_desktop_output = false;
            let mut output_names = Vec::new();
            let mut oi = 0u32;
            while let Ok(output) = adapter.EnumOutputs(oi) {
                if let Ok(od) = output.GetDesc() {
                    if od.AttachedToDesktop.as_bool() {
                        has_desktop_output = true;
                    }
                    output_names.push(wide_to_string(&od.DeviceName));
                }
                oi += 1;
            }

            out.push(DxgiAdapterInfo {
                index,
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
                description: wide_to_string(&desc.Description),
                dedicated_vram: desc.DedicatedVideoMemory as u64,
                is_software: (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0,
                luid: luid_to_u64(desc.AdapterLuid),
                has_desktop_output,
                output_names,
            });
            index += 1;
        }
        Ok(out)
    }
}

fn enumerate_active_paths() -> Vec<ActivePathInfo> {
    let mut out = Vec::new();
    unsafe {
        let mut num_paths = 0u32;
        let mut num_modes = 0u32;
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut num_paths, &mut num_modes).0 != 0
        {
            return out;
        }
        if num_paths == 0 {
            return out;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); num_paths as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); num_modes as usize];
        let mut nump = num_paths;
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut nump,
            paths.as_mut_ptr(),
            &mut num_modes,
            modes.as_mut_ptr(),
            None,
        )
        .0 != 0
        {
            return out;
        }

        for p in paths.iter().take(nump as usize) {
            let mut an = DISPLAYCONFIG_ADAPTER_NAME::default();
            an.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME;
            an.header.size = std::mem::size_of::<DISPLAYCONFIG_ADAPTER_NAME>() as u32;
            an.header.adapterId = p.targetInfo.adapterId;
            an.header.id = p.targetInfo.id;
            let pnp_instance_id = if DisplayConfigGetDeviceInfo(&mut an.header) == 0 {
                normalize_display_path(&wide_to_string(&an.adapterDevicePath)).unwrap_or_default()
            } else {
                String::new()
            };
            out.push(ActivePathInfo {
                luid: luid_to_u64(p.targetInfo.adapterId),
                pnp_instance_id,
            });
        }
    }
    out
}

fn enumerate_gdi_displays() -> Vec<GdiAdapterInfo> {
    let mut out = Vec::new();
    unsafe {
        let mut index = 0u32;
        loop {
            let mut dd = DISPLAY_DEVICEW::default();
            dd.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as u32;
            if !EnumDisplayDevicesW(None, index, &mut dd, 0).as_bool() {
                break;
            }
            index += 1;
            let flags = dd.StateFlags.0;
            let excluded = DISPLAY_DEVICE_MIRRORING_DRIVER.0
                | DISPLAY_DEVICE_REMOTE.0
                | DISPLAY_DEVICE_RDPUDD.0;
            out.push(GdiAdapterInfo {
                name: wide_to_string(&dd.DeviceName),
                is_active: (flags & DISPLAY_DEVICE_ACTIVE.0) != 0 && (flags & excluded) == 0,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pnp(id: &str, desc: &str, problem: u32) -> PnpAdapter {
        PnpAdapter {
            instance_id: id.to_string(),
            description: desc.to_string(),
            problem_code: problem,
            pci_ids: parse_pci_ven_dev(id),
        }
    }

    fn dxgi(
        index: u32,
        vendor: u32,
        device: u32,
        name: &str,
        vram_gb: u64,
        software: bool,
        luid: u64,
        outputs: &[&str],
    ) -> DxgiAdapterInfo {
        DxgiAdapterInfo {
            index,
            vendor_id: vendor,
            device_id: device,
            description: name.to_string(),
            dedicated_vram: vram_gb * 1024 * 1024 * 1024,
            is_software: software,
            luid,
            has_desktop_output: !outputs.is_empty(),
            output_names: outputs.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn parses_vendor_and_device_hex_from_pci_strings() {
        assert_eq!(
            parse_pci_ven_dev(
                r"PCI\VEN_10DE&DEV_1E07&SUBSYS_12FA10DE&REV_A1\4&38CDDA95&0&0008"
            ),
            Some((0x10DE, 0x1E07))
        );
        assert_eq!(0x10DE, 4318);
        assert_eq!(0x1E07, 7687);
        assert_eq!(
            parse_pci_ven_dev(r"pci\ven_8086&dev_9a49"),
            Some((0x8086, 0x9A49))
        );
        assert_eq!(parse_pci_ven_dev(r"ROOT\DISPLAY\0000"), None);
        assert_eq!(parse_pci_ven_dev(r"Root\MetaVirtualScreenDriver"), None);
        assert_eq!(parse_pci_ven_dev(r"PCI\VEN_10D&DEV_1E07"), None);
    }

    #[test]
    fn normalizes_displayconfig_paths_to_pnp_instance_ids() {
        let path = r"\\?\PCI#VEN_10DE&DEV_1E07&SUBSYS_12FA10DE&REV_A1#4&38cdda95&0&0008#{5b45201d-f2f2-4f3b-85bb-30ff1f953599}";
        assert_eq!(
            normalize_display_path(path).as_deref(),
            Some(r"PCI\VEN_10DE&DEV_1E07&SUBSYS_12FA10DE&REV_A1\4&38CDDA95&0&0008")
        );
        assert_eq!(normalize_display_path(r"ROOT\DISPLAY\0000"), None);
    }

    /// The exact machine setup reported by the user: Meta Virtual Monitor at
    /// ROOT\DISPLAY\0000 (problem 0) plus the NVIDIA RTX 2080 Ti driving the
    /// monitor, plus Microsoft's software WARP adapter in DXGI.
    #[test]
    fn weeds_out_meta_virtual_monitor_and_warp() {
        let pnp = vec![
            pnp(r"ROOT\DISPLAY\0000", "Meta Virtual Monitor", 0),
            pnp(
                r"PCI\VEN_10DE&DEV_1E07&SUBSYS_12FA10DE&REV_A1\4&38CDDA95&0&0008",
                "NVIDIA GeForce RTX 2080 Ti",
                0,
            ),
        ];
        let dxgi = vec![
            dxgi(0, 0x10DE, 0x1E07, "NVIDIA GeForce RTX 2080 Ti", 11, false, 56973, &[r"\\.\DISPLAY1"]),
            dxgi(1, 0x10DE, 0x1E07, "NVIDIA GeForce RTX 2080 Ti", 11, false, 113728, &[]),
            dxgi(2, 0x1414, 0x008C, "Microsoft Basic Render Driver", 0, true, 71996, &[]),
        ];
        let active = vec![ActivePathInfo {
            luid: 56973,
            pnp_instance_id: r"PCI\VEN_10DE&DEV_1E07&SUBSYS_12FA10DE&REV_A1\4&38CDDA95&0&0008".to_string(),
        }];
        let gdi = vec![GdiAdapterInfo { name: r"\\.\DISPLAY1".to_string(), is_active: true }];

        let (gpu, _) = select_gpu(&pnp, &dxgi, &active, &gdi).unwrap();
        assert_eq!(gpu.vendor_id, 4318);
        assert_eq!(gpu.device_id, 7687);
        assert_eq!(gpu.name, "NVIDIA GeForce RTX 2080 Ti");
        assert!(gpu.instance_id.starts_with(r"PCI\VEN_10DE"));
    }

    /// An Intel integrated GPU enabled in BIOS (no monitor plugged in, small
    /// stolen VRAM) must lose to the discrete NVIDIA/AMD card driving the desktop.
    #[test]
    fn prefers_discrete_gpu_over_integrated_and_virtual() {
        let pnp = vec![
            pnp(r"PCI\VEN_8086&DEV_9A49&SUBSYS_12345678\3&11583659&0&10", "Intel(R) Iris(R) Xe Graphics", 0),
            pnp(r"ROOT\DISPLAY\0000", "Meta Virtual Monitor", 0),
            pnp(r"PCI\VEN_1002&DEV_73BF&SUBSYS_12341002\4&ABCDEF&0&0008", "AMD Radeon RX 6800 XT", 0),
            // USB display link virtual adapter — non-PCI instance ID.
            pnp(r"USB\VID_17E9&PID_4301\12345", "DisplayLink USB Device", 0),
        ];
        let dxgi = vec![
            dxgi(0, 0x1002, 0x73BF, "AMD Radeon RX 6800 XT", 16, false, 222, &[r"\\.\DISPLAY1"]),
            dxgi(1, 0x8086, 0x9A49, "Intel(R) Iris(R) Xe Graphics", 1, false, 333, &[]),
            dxgi(2, 0x1414, 0x008C, "Microsoft Basic Render Driver", 0, true, 444, &[]),
        ];
        let active = vec![ActivePathInfo {
            luid: 222,
            pnp_instance_id: r"PCI\VEN_1002&DEV_73BF&SUBSYS_12341002\4&ABCDEF&0&0008".to_string(),
        }];
        let gdi = vec![GdiAdapterInfo { name: r"\\.\DISPLAY1".to_string(), is_active: true }];

        let (gpu, _) = select_gpu(&pnp, &dxgi, &active, &gdi).unwrap();
        assert_eq!(gpu.name, "AMD Radeon RX 6800 XT");
        assert_eq!(gpu.vendor_id, 0x1002);
        assert_eq!(gpu.device_id, 0x73BF);
    }

    /// Same vendor on iGPU and dGPU (AMD Ryzen iGPU + Radeon dGPU): they are
    /// distinguished by their DeviceID and VRAM/active display scoring, never
    /// confused with each other.
    #[test]
    fn distinguishes_amd_igpu_from_amd_dgpu_with_same_vendor() {
        let pnp = vec![
            pnp(r"PCI\VEN_1002&DEV_164C&SUBSYS_11111002\4&111&0&0040", "AMD Radeon(TM) Graphics", 0),
            pnp(r"PCI\VEN_1002&DEV_73BF&SUBSYS_22221002\4&222&0&0008", "AMD Radeon RX 6800 XT", 0),
        ];
        let dxgi = vec![
            dxgi(0, 0x1002, 0x73BF, "AMD Radeon RX 6800 XT", 16, false, 10, &[r"\\.\DISPLAY1"]),
            dxgi(1, 0x1002, 0x164C, "AMD Radeon(TM) Graphics", 0, false, 20, &[]),
        ];
        // iGPU also drives a virtual secondary display attached to the desktop.
        let active = vec![
            ActivePathInfo {
                luid: 10,
                pnp_instance_id: r"PCI\VEN_1002&DEV_73BF&SUBSYS_22221002\4&222&0&0008".to_string(),
            },
            ActivePathInfo {
                luid: 20,
                pnp_instance_id: r"PCI\VEN_1002&DEV_164C&SUBSYS_11111002\4&111&0&0040".to_string(),
            },
        ];
        let gdi = vec![GdiAdapterInfo { name: r"\\.\DISPLAY1".to_string(), is_active: true }];

        let (gpu, _) = select_gpu(&pnp, &dxgi, &active, &gdi).unwrap();
        assert_eq!(gpu.device_id, 0x73BF);
    }

    /// Pass 1 ignores broken PCI adapters; if only a non-PCI display device
    /// remains, DXGI still finds the real hardware adapter via active LUID.
    #[test]
    fn falls_back_to_dxgi_when_no_healthy_pci_candidate() {
        let pnp = vec![pnp(r"ROOT\DISPLAY\0000", "Meta Virtual Monitor", 0)];
        let dxgi = vec![
            dxgi(0, 0x10DE, 0x2684, "NVIDIA GeForce RTX 4090", 24, false, 777, &[r"\\.\DISPLAY1"]),
            dxgi(1, 0x1414, 0x008C, "Microsoft Basic Render Driver", 0, true, 888, &[]),
        ];
        let active = vec![ActivePathInfo { luid: 777, pnp_instance_id: String::new() }];
        let gdi = vec![GdiAdapterInfo { name: r"\\.\DISPLAY1".to_string(), is_active: true }];

        let (gpu, _) = select_gpu(&pnp, &dxgi, &active, &gdi).unwrap();
        assert_eq!(gpu.vendor_id, 0x10DE);
        assert_eq!(gpu.device_id, 0x2684);
    }

    /// Never returns software-only adapters (WARP) — returns an error instead
    /// so the caller does not write IDs that reset CS2 settings.
    #[test]
    fn errors_when_only_software_rasterizer_exists() {
        let pnp = vec![pnp(r"ROOT\DISPLAY\0000", "Meta Virtual Monitor", 0)];
        let dxgi = vec![dxgi(0, 0x1414, 0x008C, "Microsoft Basic Render Driver", 0, true, 1, &[])];
        assert!(select_gpu(&pnp, &dxgi, &[], &[]).is_err());
    }

    #[test]
    fn live_detection_returns_non_software_gpu() {
        // On a machine without a hardware display adapter (unlikely outside
        // headless containers) detection is allowed to return an error; on a
        // real PC it must never return the software WARP rasterizer.
        if let Ok(gpu) = find_primary_gpu() {
            assert_ne!((gpu.vendor_id, gpu.device_id), (0x1414, 0x008C));
            assert!(gpu.vendor_id != 0 || gpu.device_id != 0);
        }
    }
}
