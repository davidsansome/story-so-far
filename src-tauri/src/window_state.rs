use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use storysofar_core::config::config_file_path;
use tauri::{LogicalSize, PhysicalSize, Size, WebviewWindow, Window};
use tracing::warn;

pub const DEFAULT_WINDOW_WIDTH: f64 = 1220.0;
pub const DEFAULT_WINDOW_HEIGHT: f64 = 840.0;
pub const MIN_WINDOW_WIDTH: f64 = 820.0;
pub const MIN_WINDOW_HEIGHT: f64 = 600.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedWindowSize {
    pub width: f64,
    pub height: f64,
    pub maximized: bool,
}

impl Default for SavedWindowSize {
    fn default() -> Self {
        Self {
            width: DEFAULT_WINDOW_WIDTH,
            height: DEFAULT_WINDOW_HEIGHT,
            maximized: false,
        }
    }
}

impl SavedWindowSize {
    pub fn sanitized(&self, max_bounds: Option<(f64, f64)>) -> Self {
        let mut width = if self.width.is_finite() && self.width > 0.0 {
            self.width
        } else {
            DEFAULT_WINDOW_WIDTH
        };
        let mut height = if self.height.is_finite() && self.height > 0.0 {
            self.height
        } else {
            DEFAULT_WINDOW_HEIGHT
        };

        width = width.max(MIN_WINDOW_WIDTH);
        height = height.max(MIN_WINDOW_HEIGHT);

        if let Some((max_w, max_h)) = max_bounds {
            if max_w.is_finite() && max_w > 0.0 {
                width = width.min(max_w.max(MIN_WINDOW_WIDTH));
            }
            if max_h.is_finite() && max_h > 0.0 {
                height = height.min(max_h.max(MIN_WINDOW_HEIGHT));
            }
        }

        Self {
            width,
            height,
            maximized: self.maximized,
        }
    }
}

pub fn window_state_path() -> PathBuf {
    config_file_path().with_file_name("window-state.json")
}

pub fn load_from_path(path: &Path) -> Option<SavedWindowSize> {
    if !path.exists() {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<SavedWindowSize>(&raw).ok()
}

pub fn save_to_path(path: &Path, state: &SavedWindowSize) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let json = serde_json::to_string_pretty(state)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::Other, err))?;
    std::fs::write(path, json)
}

pub struct WindowSizeTracker {
    path: PathBuf,
    state: Mutex<SavedWindowSize>,
}

impl WindowSizeTracker {
    pub fn new(path: PathBuf) -> Self {
        let initial = load_from_path(&path)
            .map(|saved| saved.sanitized(None))
            .unwrap_or_default();
        Self {
            path,
            state: Mutex::new(initial),
        }
    }

    pub fn snapshot(&self) -> SavedWindowSize {
        self.state.lock().unwrap().clone()
    }

    pub fn restore_window(&self, window: &WebviewWindow) {
        let Some(saved) = load_from_path(&self.path) else {
            return;
        };

        let max_bounds = window
            .current_monitor()
            .ok()
            .flatten()
            .or_else(|| window.primary_monitor().ok().flatten())
            .map(|monitor| {
                let logical = monitor.size().to_logical::<f64>(monitor.scale_factor());
                (logical.width, logical.height)
            });

        let restored = saved.sanitized(max_bounds);
        *self.state.lock().unwrap() = restored.clone();

        if let Err(err) = window.set_size(Size::Logical(LogicalSize::new(
            restored.width,
            restored.height,
        ))) {
            warn!("Failed to restore window size: {err}");
        }

        if restored.maximized {
            if let Err(err) = window.maximize() {
                warn!("Failed to restore maximized window state: {err}");
            }
        }
    }

    pub fn record_dimensions(
        &self,
        logical_width: f64,
        logical_height: f64,
        is_minimized: bool,
        is_maximized: bool,
    ) {
        if is_minimized
            || !logical_width.is_finite()
            || !logical_height.is_finite()
            || logical_width <= 0.0
            || logical_height <= 0.0
        {
            return;
        }

        let mut state = self.state.lock().unwrap();
        state.maximized = is_maximized;
        if !is_maximized {
            state.width = logical_width.max(MIN_WINDOW_WIDTH);
            state.height = logical_height.max(MIN_WINDOW_HEIGHT);
        }
    }

    pub fn record_resize(&self, window: &Window, physical_size: PhysicalSize<u32>) {
        if physical_size.width == 0 || physical_size.height == 0 {
            return;
        }
        let is_minimized = window.is_minimized().unwrap_or(false);
        let is_maximized = window.is_maximized().unwrap_or(false);
        let scale_factor = window.scale_factor().unwrap_or(1.0);
        let logical = physical_size.to_logical::<f64>(scale_factor);
        self.record_dimensions(logical.width, logical.height, is_minimized, is_maximized);
    }

    pub fn record_from_window(&self, window: &Window) {
        if !window.is_visible().unwrap_or(false) {
            return;
        }
        let Ok(size) = window.inner_size() else {
            return;
        };
        self.record_resize(window, size);
    }

    pub fn record_from_webview_window(&self, window: &WebviewWindow) {
        if !window.is_visible().unwrap_or(false) {
            return;
        }
        let Ok(size) = window.inner_size() else {
            return;
        };
        if size.width == 0 || size.height == 0 {
            return;
        }
        let is_minimized = window.is_minimized().unwrap_or(false);
        let is_maximized = window.is_maximized().unwrap_or(false);
        let scale_factor = window.scale_factor().unwrap_or(1.0);
        let logical = size.to_logical::<f64>(scale_factor);
        self.record_dimensions(logical.width, logical.height, is_minimized, is_maximized);
    }

    pub fn save(&self) {
        let snapshot = self.snapshot();
        if let Err(err) = save_to_path(&self.path, &snapshot) {
            warn!(
                "Failed to save window size to {}: {err}",
                self.path.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir()
            .join(format!("storysofar-window-state-{nanos}"))
            .join(name)
    }

    #[test]
    fn sanitize_clamps_to_min_and_monitor_bounds() {
        let small = SavedWindowSize {
            width: 300.0,
            height: 200.0,
            maximized: false,
        };
        assert_eq!(
            small.sanitized(Some((1920.0, 1080.0))),
            SavedWindowSize {
                width: MIN_WINDOW_WIDTH,
                height: MIN_WINDOW_HEIGHT,
                maximized: false,
            }
        );

        let oversized = SavedWindowSize {
            width: 3200.0,
            height: 2000.0,
            maximized: true,
        };
        assert_eq!(
            oversized.sanitized(Some((1920.0, 1080.0))),
            SavedWindowSize {
                width: 1920.0,
                height: 1080.0,
                maximized: true,
            }
        );

        let invalid = SavedWindowSize {
            width: f64::NAN,
            height: -50.0,
            maximized: false,
        };
        assert_eq!(
            invalid.sanitized(None),
            SavedWindowSize {
                width: DEFAULT_WINDOW_WIDTH,
                height: DEFAULT_WINDOW_HEIGHT,
                maximized: false,
            }
        );
    }

    #[test]
    fn tracker_preserves_normal_size_when_maximized_or_minimized() {
        let path = unique_temp_path("window-state.json");
        let tracker = WindowSizeTracker::new(path.clone());

        tracker.record_dimensions(1400.0, 920.0, false, false);
        assert_eq!(
            tracker.snapshot(),
            SavedWindowSize {
                width: 1400.0,
                height: 920.0,
                maximized: false,
            }
        );

        // Maximizing should record maximized=true without overwriting normal dimensions
        tracker.record_dimensions(2560.0, 1440.0, false, true);
        assert_eq!(
            tracker.snapshot(),
            SavedWindowSize {
                width: 1400.0,
                height: 920.0,
                maximized: true,
            }
        );

        // Minimizing should be ignored completely
        tracker.record_dimensions(0.0, 0.0, true, false);
        assert_eq!(
            tracker.snapshot(),
            SavedWindowSize {
                width: 1400.0,
                height: 920.0,
                maximized: true,
            }
        );

        tracker.save();
        let loaded = load_from_path(&path).expect("saved state should load");
        assert_eq!(
            loaded,
            SavedWindowSize {
                width: 1400.0,
                height: 920.0,
                maximized: true,
            }
        );

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
