//! GPU adapter identity for the diagnostics report.

use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

/// Human-readable name of the first DXGI adapter with an output, for
/// the diagnostics report (cold path: factory + short enumeration).
pub(crate) fn primary_adapter_description() -> Option<String> {
    // SAFETY: the factory and each enumerated adapter are COM objects
    // created by these calls and held in locals for the query.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1().ok()? };
    let mut index = 0u32;
    loop {
        // SAFETY: factory outlives the enumeration.
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
            return None;
        };
        index += 1;
        // SAFETY: adapter is alive in this iteration.
        let Ok(output) = (unsafe { adapter.EnumOutputs(0) }) else {
            continue;
        };
        drop(output);
        // SAFETY: adapter is alive in this iteration.
        let Ok(desc) = (unsafe { adapter.GetDesc() }) else {
            continue;
        };
        let name = String::from_utf16_lossy(&desc.Description)
            .trim_matches('\0')
            .trim()
            .to_owned();
        return (!name.is_empty()).then_some(name);
    }
}
