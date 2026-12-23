//! `std::screen::audio`: the channel imports, the commands the engine sends to the platform's
//! audio backend, and the audio model that produces them.

pub(crate) mod model;
#[cfg(test)]
mod tests;

use kagari_vm::{Trap, Value, Vm};

use crate::HostCtx;
use crate::screen::model::{Animation, PartTarget, PendingChange, PropTarget};
use crate::screen::parts::{Receiver, part_ref, receiver};
use crate::screen::{commit, part_of, pending, pending_of, read_screen};
use crate::values::{self, decode_audio_fade, decode_loop_spec, host_trap, loop_value};

pub(crate) use model::AudioModel;

/// Records what started playing as heard and the movies that started as watched; a new entry
/// invalidates `Heard` or `Watched`.
pub(crate) fn flush_played(
    audio: &mut AudioModel,
    system: &mut crate::system::SystemState,
    ui: &mut crate::ui::UiState,
) {
    for id in audio.drain_heard() {
        if system.mark_heard(id) {
            ui.invalidate(crate::ui::SourceKey::Heard(id));
        }
    }
    for id in audio.drain_watched() {
        if system.mark_watched(id) {
            ui.invalidate(crate::ui::SourceKey::Watched(id));
        }
    }
}

/// A mixer bus.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Bus {
    Music,
    Sound,
    Voice,
}

/// `std::screen::audio::FadeCurve`: how the amplitude moves during a fade.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FadeCurve {
    ConstantPower,
    ConstantGain,
    Exponential,
}

impl FadeCurve {
    /// The variant at `index` in declaration order.
    pub(crate) fn from_index(index: u32) -> Option<FadeCurve> {
        match index {
            0 => Some(FadeCurve::ConstantPower),
            1 => Some(FadeCurve::ConstantGain),
            2 => Some(FadeCurve::Exponential),
            _ => None,
        }
    }

    /// The linear amplitude of a fade-in at `progress` (0.0..=1.0). A fade-out at `progress` is
    /// `gain(1.0 - progress)`.
    pub fn gain(self, progress: f32) -> f32 {
        match self {
            FadeCurve::ConstantPower => (progress * std::f32::consts::FRAC_PI_2).sin(),
            FadeCurve::ConstantGain => progress,
            // -60 dB to 0 dB; exact silence at the quiet end.
            FadeCurve::Exponential if progress <= 0.0 => 0.0,
            FadeCurve::Exponential => 10f32.powf(3.0 * (progress - 1.0)),
        }
    }
}

/// A fade over `ms` milliseconds; 0 changes at once.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Fade {
    pub ms: u32,
    pub curve: FadeCurve,
}

impl Fade {
    pub const NONE: Fade = Fade::exponential(0);

    pub const fn exponential(ms: u32) -> Fade {
        Fade {
            ms,
            curve: FadeCurve::Exponential,
        }
    }
}

/// What the platform's audio backend does. Gains are linear amplitude.
#[derive(Clone, Debug, PartialEq)]
pub enum AudioCommand {
    /// Master × bus volume, already multiplied.
    SetBusGain {
        bus: Bus,
        gain: f32,
    },
    Play {
        id: u64,
        path: String,
        bus: Bus,
        start_ms: u32,
        end_ms: Option<u32>,
        loop_region: Option<(u32, Option<u32>)>,
        gain: f32,
        /// Starts once `delay_ms` has passed.
        fade_in: Fade,
        delay_ms: u32,
    },
    /// Moves the gain of a sound, linearly in decibels.
    SetGain {
        id: u64,
        gain: f32,
        tween_ms: u32,
    },
    Stop {
        id: u64,
        fade_out: Fade,
    },
    Restart {
        id: u64,
    },
    /// The audio of the movie at `path`, on the Music bus, from its start; `looping` loops the
    /// whole movie.
    PlayMovie {
        id: u64,
        path: String,
        looping: bool,
        gain: f32,
    },
    /// Freezes a playing sound where it is.
    Pause {
        id: u64,
    },
    /// Continues a paused sound.
    Resume {
        id: u64,
    },
}

import_table!(
    /// The `#[builtin]` methods of `std::screen::audio`.
    AudioImport {
        Get = "std::screen::audio::Channel::get" const(1),
        Change = "std::screen::audio::Channel::change" const(2),
        Stop = "std::screen::audio::Channel::stop" const(1),
        Volume = "std::screen::audio::Channel::volume" const(1),
        FadeApplyAnimation = "std::screen::audio::ChannelChange::apply_animation" const(2),
    }
);

impl AudioImport {
    /// Runs the import on `args` (the receiver first).
    pub fn call(self, ctx: &mut HostCtx, vm: &mut Vm, args: Vec<Value>) -> Result<Value, Trap> {
        use AudioImport as I;
        let path = self.path();
        let std = &ctx.state.std;
        let rcv = receiver(vm, path, args.first())?;
        let part = match self {
            I::FadeApplyAnimation => {
                let pending_change = pending_of(rcv, path)?;
                if !matches!(pending_change.change, PendingChange::Channel(..)) {
                    return Err(host_trap(format!(
                        "`{path}`: receiver is not a `ChannelChange`"
                    )));
                }
                let fade = decode_audio_fade(std, &values::arg(vm, path, &args, 1)?)?;
                return commit(vm, pending_change, Animation::Fade(fade));
            }
            I::Get | I::Change | I::Stop | I::Volume => part_of(rcv, path)?,
        };
        let PartTarget::Channel(channel) = part.target else {
            return Err(host_trap(format!("`{path}`: receiver is not a `Channel`")));
        };
        if self == I::Get {
            let rcv = Receiver::Part(part);
            let track = read_screen(vm, &rcv, |s| Ok(s.logical.channel(channel).track.clone()))?;
            return Ok(match track {
                Some(track) => std.some(loop_value(std, &track)),
                None => std.none(),
            });
        }
        if self == I::Change {
            let value = values::arg(vm, path, &args, 1)?;
            let track = decode_loop_spec(std, &ctx.state.program, &value)?;
            return pending(&part.screen, PendingChange::Channel(channel, Some(track)));
        }
        if self == I::Stop {
            return pending(&part.screen, PendingChange::Channel(channel, None));
        }
        Ok(part_ref(
            &part.screen,
            PartTarget::Prop(PropTarget::ChannelVolume(channel)),
        ))
    }
}
