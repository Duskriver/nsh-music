//! Android maps AAudio's power-saving request to AUDIO_OUTPUT_FLAG_DEEP_BUFFER.
//! Audio policy still has the final say for the current speaker, headset or DAC.

#[cfg(target_os = "android")]
use ndk::audio::{
    AudioCallbackResult, AudioDirection, AudioFormat, AudioPerformanceMode, AudioStream,
    AudioStreamBuilder, Clockid,
};

#[cfg(target_os = "android")]
use super::{OutputRenderer, OutputStream, now_us};

#[cfg(target_os = "android")]
pub(super) fn deep_buffer(mut renderer: OutputRenderer) -> Option<OutputStream> {
    let channels = renderer.config.channels;
    let rate = renderer.config.sample_rate;
    // The API 26 defaults are media usage and music content. Let Android set
    // the buffer and burst sizes for the negotiated route.
    let stream = AudioStreamBuilder::new()
        .ok()?
        .direction(AudioDirection::Output)
        .performance_mode(AudioPerformanceMode::PowerSaving)
        .format(AudioFormat::PCM_Float)
        .channel_count(i32::from(channels))
        .sample_rate(i32::try_from(rate).ok()?)
        .data_callback(Box::new(move |stream, data, frames| {
            let callback_us = now_us();
            let delay = output_delay_us(stream, rate);
            let Some(len) = usize::try_from(frames)
                .ok()
                .and_then(|n| n.checked_mul(usize::from(channels)))
                .filter(|&n| n <= isize::MAX as usize / size_of::<f32>())
            else {
                return AudioCallbackResult::Stop;
            };
            if data.is_null() {
                return AudioCallbackResult::Stop;
            }
            // SAFETY: AAudio lends this callback an exclusive output buffer of
            // 'frames' interleaved frames. We verify the stream layout before
            // starting and initialize the samples before borrowing them as f32.
            let samples = unsafe {
                let ptr = data.cast::<f32>();
                ptr.write_bytes(0, len);
                std::slice::from_raw_parts_mut(ptr, len)
            };
            renderer.render(samples, callback_us, delay);
            AudioCallbackResult::Continue
        }))
        .error_callback(Box::new(|_, error| log::warn!("AAudio output: {error}")))
        .open_stream()
        .inspect_err(|error| log::warn!("AAudio music output unavailable: {error}"))
        .ok()?;
    if stream.format() != AudioFormat::PCM_Float
        || stream.channel_count() != i32::from(channels)
        || stream.sample_rate() != rate as i32
    {
        return None;
    }
    log::debug!("AAudio music output: {:?}", stream.performance_mode());
    Some(OutputStream::AAudio(stream))
}

#[cfg(target_os = "android")]
fn output_delay_us(stream: &AudioStream, rate: u32) -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: now points to writable storage for one timespec.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) } != 0 {
        return 0;
    }
    let Ok(anchor) = stream.timestamp(Clockid::Monotonic) else {
        return 0;
    };
    let now_ns = i128::from(now.tv_sec) * 1_000_000_000 + i128::from(now.tv_nsec);
    frame_delay_us(
        now_ns,
        anchor.time_nanoseconds,
        anchor.frame_position,
        stream.frames_written(),
        rate,
    )
}

// Project the hardware timestamp to the first frame of this callback. Only
// the relative delay is meaningful in the music room's process-local clock.
fn frame_delay_us(now_ns: i128, anchor_ns: i64, played: i64, written: i64, rate: u32) -> u64 {
    let frames = i128::from(written) - i128::from(played);
    let at_ns = i128::from(anchor_ns) + frames * 1_000_000_000 / i128::from(rate);
    u64::try_from((at_ns - now_ns) / 1_000).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{super::measured_delay_us, frame_delay_us};

    #[test]
    fn deep_buffer_delay_includes_queued_frames_and_the_age_of_the_timestamp() {
        // 12,000 frames at 48 kHz, measured 20 ms before the callback.
        let delay = frame_delay_us(1_020_000_000, 1_000_000_000, 48_000, 60_000, 48_000);
        assert_eq!(delay, 230_000);
        assert_eq!(measured_delay_us(delay, 0, 80_000), delay);
        assert_eq!(frame_delay_us(0, 0, 0, 4_410, 44_100), 100_000);
    }

    #[test]
    fn stale_timestamps_reuse_the_last_delay_or_one_buffer_at_startup() {
        let late = frame_delay_us(2_000_000_000, 1_000_000_000, 48_000, 48_480, 48_000);
        assert_eq!(late, 0);
        assert_eq!(measured_delay_us(late, 0, 80_000), 80_000);
        assert_eq!(measured_delay_us(late, 230_000, 80_000), 230_000);
        assert_eq!(measured_delay_us(900_000, 230_000, 80_000), 230_000);
    }
}
