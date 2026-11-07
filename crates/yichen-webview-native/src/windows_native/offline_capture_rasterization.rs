use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_BOUNDS_MODE, COREWEBVIEW2_BOUNDS_MODE_USE_RAW_PIXELS, ICoreWebView2Controller,
    ICoreWebView2Controller3,
};
use windows::core::{BOOL, Interface};

use crate::NativeWebviewError;

pub const OFFLINE_CAPTURE_SCALE: u32 = 2;

/// Configure a newly created, private offline capture view, not an interactive
/// browser. Its caller supplies physical bounds at this fixed output scale.
pub fn configure_offline_capture_rasterization(
    controller: &ICoreWebView2Controller,
) -> Result<(), NativeWebviewError> {
    let configure = || -> windows::core::Result<bool> {
        let controller3: ICoreWebView2Controller3 = controller.cast()?;
        let mut scale = 0.0;
        let mut zoom = 0.0;
        let mut detects_monitor = BOOL::default();
        let mut bounds_mode = COREWEBVIEW2_BOUNDS_MODE::default();
        unsafe {
            controller3.SetShouldDetectMonitorScaleChanges(false)?;
            controller3.SetBoundsMode(COREWEBVIEW2_BOUNDS_MODE_USE_RAW_PIXELS)?;
            controller3.SetRasterizationScale(f64::from(OFFLINE_CAPTURE_SCALE))?;
            controller.SetZoomFactor(1.0)?;
            controller3.RasterizationScale(&mut scale)?;
            controller3.ShouldDetectMonitorScaleChanges(&mut detects_monitor)?;
            controller3.BoundsMode(&mut bounds_mode)?;
            controller.ZoomFactor(&mut zoom)?;
        }
        Ok(settings_match(
            scale,
            zoom,
            detects_monitor.as_bool(),
            bounds_mode,
        ))
    };
    match configure() {
        Ok(true) => Ok(()),
        _ => Err(NativeWebviewError::CaptureScaleUnavailable),
    }
}

fn settings_match(
    scale: f64,
    zoom: f64,
    detects_monitor: bool,
    mode: COREWEBVIEW2_BOUNDS_MODE,
) -> bool {
    scale == f64::from(OFFLINE_CAPTURE_SCALE)
        && zoom == 1.0
        && !detects_monitor
        && mode == COREWEBVIEW2_BOUNDS_MODE_USE_RAW_PIXELS
}

#[cfg(test)]
mod tests {
    use super::*;
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_BOUNDS_MODE_USE_RASTERIZATION_SCALE;

    #[test]
    fn offline_capture_requires_fixed_scale_and_physical_bounds() {
        let raw = COREWEBVIEW2_BOUNDS_MODE_USE_RAW_PIXELS;
        assert!(settings_match(2.0, 1.0, false, raw));
        for scale in [0.0, 1.25, 1.5, f64::NAN, f64::INFINITY] {
            assert!(!settings_match(scale, 1.0, false, raw));
        }
        assert!(!settings_match(2.0, 1.25, false, raw));
        assert!(!settings_match(2.0, 1.0, true, raw));
        assert!(!settings_match(
            2.0,
            1.0,
            false,
            COREWEBVIEW2_BOUNDS_MODE_USE_RASTERIZATION_SCALE
        ));
    }
}
