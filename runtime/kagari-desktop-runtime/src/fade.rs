//! Fades with a [`FadeCurve`]. kira moves every volume linearly in decibels, which can express
//! neither constant power nor constant gain, so [`Faded`] wraps a sound and scales the frames it
//! produces.

use std::time::Duration;

use kagari_engine::{Fade, FadeCurve};
use kira::command::{CommandReader, CommandWriter, command_writer_and_reader};
use kira::info::Info;
use kira::sound::{Sound, SoundData};
use kira::{Easing, Frame, StartTime, Tween};

/// `data` fading in with `fade_in` once its start delay of `delay_ms` has passed.
pub(crate) struct Faded<D> {
    pub data: D,
    pub fade_in: Fade,
    pub delay_ms: u32,
}

impl<D: SoundData> SoundData for Faded<D> {
    type Error = D::Error;
    type Handle = (D::Handle, Fader);

    fn into_sound(self) -> Result<(Box<dyn Sound>, Self::Handle), Self::Error> {
        let (inner, handle) = self.data.into_sound()?;
        let (writer, fade_out) = command_writer_and_reader();
        let sound = FadedSound {
            inner,
            envelope: Envelope::fade_in(self.fade_in, self.delay_ms),
            fade_out,
        };
        Ok((Box::new(sound), (handle, Fader(writer))))
    }
}

/// Fades a [`Faded`] sound out.
pub(crate) struct Fader(CommandWriter<Fade>);

impl Fader {
    /// Starts fading out. The result ends the sound when the fade is over: pass it to `stop` of
    /// the sound's own handle.
    pub fn fade_out(&mut self, fade: Fade) -> Tween {
        self.0.write(fade);
        Tween {
            start_time: StartTime::Delayed(Duration::from_millis(u64::from(fade.ms))),
            duration: Duration::ZERO,
            easing: Easing::Linear,
        }
    }
}

struct FadedSound {
    inner: Box<dyn Sound>,
    envelope: Envelope,
    fade_out: CommandReader<Fade>,
}

impl Sound for FadedSound {
    fn on_start_processing(&mut self) {
        // The fade is written before the stop, so reading them in the opposite order never sees
        // a stop without its fade.
        self.inner.on_start_processing();
        if let Some(fade) = self.fade_out.read() {
            self.envelope = self.envelope.fade_out(fade);
        }
    }

    fn process(&mut self, out: &mut [Frame], dt: f64, info: &Info) {
        self.inner.process(out, dt, info);
        self.envelope.apply(out, dt);
    }

    fn finished(&self) -> bool {
        self.inner.finished()
    }
}

/// The amplitude of a sound over its current fade; times in seconds.
struct Envelope {
    curve: FadeCurve,
    length: f64,
    /// Negative until a delayed sound starts.
    elapsed: f64,
    /// The amplitude a fade-out started from; `None` for a fade-in.
    out_from: Option<f32>,
}

fn seconds(ms: u32) -> f64 {
    f64::from(ms) / 1000.0
}

impl Envelope {
    fn fade_in(fade: Fade, delay_ms: u32) -> Envelope {
        Envelope {
            curve: fade.curve,
            length: seconds(fade.ms),
            // Without a fade the delay is the sound's alone, so its first frames are not cut.
            elapsed: if fade.ms == 0 {
                0.0
            } else {
                -seconds(delay_ms)
            },
            out_from: None,
        }
    }

    /// Fades out from the current amplitude, which a running fade-in may not have finished.
    fn fade_out(&self, fade: Fade) -> Envelope {
        Envelope {
            curve: fade.curve,
            length: seconds(fade.ms),
            elapsed: 0.0,
            out_from: Some(self.level()),
        }
    }

    fn level(&self) -> f32 {
        let progress = if self.elapsed >= self.length {
            1.0
        } else {
            (self.elapsed / self.length).max(0.0) as f32
        };
        match self.out_from {
            None => self.curve.gain(progress),
            Some(from) => from * self.curve.gain(1.0 - progress),
        }
    }

    fn apply(&mut self, out: &mut [Frame], dt: f64) {
        if self.out_from.is_none() && self.elapsed >= self.length {
            return;
        }
        for frame in out {
            let level = self.level();
            frame.left *= level;
            frame.right *= level;
            self.elapsed += dt;
        }
    }
}
