//! Which speakers or headphones play, and noticing when they go away.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rodio::cpal::traits::{DeviceTrait, HostTrait};
use rodio::cpal::{self, Device, DeviceId, ErrorKind, Host};
use rodio::stream::{DeviceSinkBuilder, DeviceSinkError, MixerDeviceSink};
use serde::{Deserialize, Serialize};

/// An audio output, as the system names it. Saved with its name so Settings
/// can still say which one it is while it is not connected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputDevice {
    pub id: String,
    pub name: String,
}

/// Every connected output. Only for the player thread: on Windows, cpal keeps
/// what the first call sets up, and crashes once that thread has ended.
pub fn devices() -> Vec<OutputDevice> {
    outputs(&cpal::default_host())
        .filter_map(|device| {
            Some(OutputDevice {
                id: device.id().ok()?.to_string(),
                name: device.description().ok()?.name().to_owned(),
            })
        })
        .collect()
}

fn outputs(host: &Host) -> impl Iterator<Item = Device> {
    host.output_devices()
        .into_iter()
        .flatten()
        // ALSA's "null" output works, and plays to nobody.
        .filter(|device| {
            device
                .description()
                .is_ok_and(|about| about.driver() != Some("null"))
        })
}

/// The output the user chose, shared with the player thread. The number goes
/// up with every choice, so an output opened for an earlier one is known.
#[derive(Default)]
pub struct OutputControl(Mutex<(u64, Option<String>)>);

impl OutputControl {
    /// Play through the output with this id, or the system's default.
    pub fn choose(&self, id: Option<String>) {
        let mut choice = self.0.lock().unwrap();
        *choice = (choice.0 + 1, id);
    }

    /// Open the chosen output. When it is not there, the system's default,
    /// and when there is none, any that works.
    pub fn open(&self) -> Result<OpenOutput, DeviceSinkError> {
        let (choice, id) = self.0.lock().unwrap().clone();
        let host = cpal::default_host();
        let chosen = id
            .and_then(|id| id.parse::<DeviceId>().ok())
            .and_then(|id| host.device_by_id(&id));
        if let Some(device) = chosen
            && let Ok(output) = OpenOutput::on(device, choice)
        {
            return Ok(output);
        }
        let failed = match host.default_output_device() {
            Some(device) => match OpenOutput::on(device, choice) {
                Ok(output) => return Ok(output),
                Err(e) => e,
            },
            None => DeviceSinkError::NoDevice,
        };
        outputs(&host)
            .find_map(|device| OpenOutput::on(device, choice).ok())
            .ok_or(failed)
    }
}

/// An open output.
pub struct OpenOutput {
    pub sink: MixerDeviceSink,
    choice: u64,
    lost: Arc<AtomicBool>,
}

impl OpenOutput {
    fn on(device: Device, choice: u64) -> Result<Self, DeviceSinkError> {
        let lost = Arc::new(AtomicBool::new(false));
        let flag = lost.clone();
        let mut sink = DeviceSinkBuilder::from_device(device)?
            // May run on the audio callback, so a lost output only sets a flag.
            .with_error_callback(move |error: cpal::Error| {
                if is_lost(error.kind()) {
                    flag.store(true, Ordering::Release);
                }
            })
            .open_sink_or_fallback()?;
        // Stopping is expected; do not print rodio's warning about it.
        sink.log_on_drop(false);
        Ok(Self { sink, choice, lost })
    }

    /// Whether to open the output again: it went away, or the user has since
    /// chosen another.
    pub fn is_stale(&self, control: &OutputControl) -> bool {
        self.lost.load(Ordering::Acquire) || self.choice != control.0.lock().unwrap().0
    }
}

/// Whether an output that reported `kind` plays no more. The others are
/// glitches, or the system moving a default output by itself.
fn is_lost(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::DeviceNotAvailable | ErrorKind::StreamInvalidated | ErrorKind::HostUnavailable
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_dead_output_is_opened_again() {
        assert!(is_lost(ErrorKind::DeviceNotAvailable));
        assert!(is_lost(ErrorKind::StreamInvalidated));
        assert!(
            !is_lost(ErrorKind::DeviceChanged),
            "the system moved it by itself"
        );
        assert!(!is_lost(ErrorKind::Xrun), "a glitch");
        assert!(!is_lost(ErrorKind::RealtimeDenied));
    }
}
