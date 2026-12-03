pub mod clip;
pub mod cue_sheet;
pub mod project;
pub mod track;
pub mod transport;

pub use clip::{
    clamp_beats, clamp_range, AudioSource, BeatFilter, Clip, ClipId, ClipPlacement, ClipRef,
    FitMode, Note, NoteEdit, NotePatch, NoteRange, PitchExpression, PitchPoint, StrumDirection,
    VelocityShape,
};
pub use cue_sheet::{CueClip, CueSheetPlan, CueTrack};
pub use project::{note_tag_key, parse_note_tag_key, HarmonyBar, NoteTag, PanLaw, Project, Section};
pub use track::{
    lane_value_at, ArticulationEvent, ArticulationSource, ArticulationSwitch, AutomationLane,
    AutomationPoint, CcSwitch, MidiEventAt, MixerChannel, MpeConfig, MpeZone, PitchRange,
    PluginInstance, Send, SendMode, SidechainSource, Track, TrackId, TrackMeta,
};
pub use transport::{Keyframe, Transport};
