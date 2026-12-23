use std::sync::OnceLock;

use windows::core::{s, w, GUID};
use windows::Devices::Power::Battery as WinrtBattery;
use windows::System::Power::BatteryStatus;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Battery {
    /// 0..=100
    pub percent: u8,
    pub charging: bool,
    pub on_ac: bool,
    /// Battery saver / energy saver on.
    pub saver: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerMode {
    /// Windows "Best power efficiency"
    Efficiency,
    /// Windows "Balanced"
    Balanced,
    /// Windows "Best performance"
    Performance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryDetails {
    /// Estimated time remaining on battery in seconds (`None` if charging or unknown).
    pub time_remaining_secs: Option<u32>,
    /// Estimated time to full charge in seconds (best-effort via WinRT BatteryReport).
    pub time_to_full_secs: Option<u32>,
    /// Current Windows power mode overlay scheme.
    pub power_mode: PowerMode,
}

const GUID_POWER_EFFICIENCY: GUID = GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a);
const GUID_POWER_BALANCED: GUID = GUID::from_u128(0x00000000_0000_0000_0000_000000000000);
const GUID_POWER_PERFORMANCE: GUID = GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238);

type GetOverlayFn = unsafe extern "system" fn(*mut GUID) -> u32;
type SetOverlayFn = unsafe extern "system" fn(*const GUID) -> u32;

struct OverlayApi {
    get: Option<GetOverlayFn>,
    set: Option<SetOverlayFn>,
}

fn overlay_api() -> &'static OverlayApi {
    static API: OnceLock<OverlayApi> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let Ok(module) = LoadLibraryW(w!("powrprof.dll")) else {
            return OverlayApi { get: None, set: None };
        };
        let get = GetProcAddress(module, s!("PowerGetEffectiveOverlayScheme"))
            .map(|p| std::mem::transmute::<_, GetOverlayFn>(p));
        let set = GetProcAddress(module, s!("PowerSetActiveOverlayScheme"))
            .map(|p| std::mem::transmute::<_, SetOverlayFn>(p));
        OverlayApi { get, set }
    })
}

/// Current Windows power mode overlay (defaults to `Balanced` if unsupported).
pub fn power_mode() -> PowerMode {
    let Some(get_fn) = overlay_api().get else {
        return PowerMode::Balanced;
    };
    let mut guid = GUID::zeroed();
    let status = unsafe { get_fn(&mut guid) };
    if status != 0 {
        return PowerMode::Balanced;
    }
    if guid == GUID_POWER_EFFICIENCY {
        PowerMode::Efficiency
    } else if guid == GUID_POWER_PERFORMANCE {
        PowerMode::Performance
    } else {
        PowerMode::Balanced
    }
}

/// Switch the active Windows power mode overlay.
pub fn set_power_mode(mode: PowerMode) {
    let Some(set_fn) = overlay_api().set else {
        return;
    };
    let guid = match mode {
        PowerMode::Efficiency => GUID_POWER_EFFICIENCY,
        PowerMode::Balanced => GUID_POWER_BALANCED,
        PowerMode::Performance => GUID_POWER_PERFORMANCE,
    };
    unsafe {
        let _ = set_fn(&guid);
    }
    crate::app::post_status();
}

/// None on desktops without a battery.
pub fn battery() -> Option<Battery> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s).ok()? };
    if s.BatteryFlag == 128 || s.BatteryLifePercent == 255 {
        return None;
    }
    Some(Battery {
        percent: s.BatteryLifePercent.min(100),
        charging: s.BatteryFlag & 8 != 0,
        on_ac: s.ACLineStatus == 1,
        saver: s.SystemStatusFlag == 1,
    })
}

/// Detailed battery telemetry (time remaining, best-effort time to full, power mode).
/// Returns `None` on desktops without a battery.
pub fn details() -> Option<BatteryDetails> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s).ok()? };
    if s.BatteryFlag == 128 || s.BatteryLifePercent == 255 {
        return None;
    }

    let charging = s.BatteryFlag & 8 != 0;
    let mut time_remaining_secs = if !charging && s.BatteryLifeTime != u32::MAX {
        Some(s.BatteryLifeTime)
    } else {
        None
    };

    let (winrt_to_full, winrt_remaining) = estimate_times_winrt(charging);
    if time_remaining_secs.is_none() && !charging {
        time_remaining_secs = winrt_remaining;
    }

    Some(BatteryDetails {
        time_remaining_secs,
        time_to_full_secs: winrt_to_full,
        power_mode: power_mode(),
    })
}

/// Best-effort estimate of `(time_to_full_secs, time_remaining_secs)` via
/// `Windows.Devices.Power.Battery.AggregateBattery().GetReport()`.
fn estimate_times_winrt(charging_hint: bool) -> (Option<u32>, Option<u32>) {
    let Ok(agg) = WinrtBattery::AggregateBattery() else {
        return (None, None);
    };
    let Ok(report) = agg.GetReport() else {
        return (None, None);
    };

    let status = report.Status().ok();
    let is_charging = charging_hint || status == Some(BatteryStatus::Charging);
    let rate_mw = report.ChargeRateInMilliwatts().ok().and_then(|r| r.Value().ok());
    let full_mwh = report.FullChargeCapacityInMilliwattHours().ok().and_then(|r| r.Value().ok());
    let rem_mwh = report.RemainingCapacityInMilliwattHours().ok().and_then(|r| r.Value().ok());

    let (Some(rate), Some(full), Some(rem)) = (rate_mw, full_mwh, rem_mwh) else {
        return (None, None);
    };
    // Some firmware reports garbage (negative or remaining above full capacity).
    if rem < 0 || full <= 0 || rem > full {
        return (None, None);
    }

    let time_to_full = if is_charging && rate > 0 && full > rem {
        let delta_mwh = (full - rem) as u64;
        let secs = delta_mwh.saturating_mul(3600) / (rate as u64);
        Some(secs.min(u32::MAX as u64) as u32)
    } else {
        None
    };

    let time_remaining = if !is_charging && rate < 0 && rem > 0 {
        let discharge_mw = (-rate as i64) as u64;
        let secs = (rem as u64).saturating_mul(3600) / discharge_mw;
        Some(secs.min(u32::MAX as u64) as u32)
    } else {
        None
    };

    (time_to_full, time_remaining)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_battery_and_details_smoke() {
        let b = battery();
        let d = details();
        let pm = power_mode();
        println!("battery={b:?}, details={d:?}, power_mode={pm:?}");
        if b.is_some() {
            assert!(d.is_some());
        }
    }
}
