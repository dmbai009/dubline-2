//! Why the room refused a request. The host sends the reason typed to guests of protocol
//! 5 and newer, together with its English text, which is all that earlier guests read;
//! from earlier hosts only the text arrives, and [`Error::from_text`] recognizes the
//! reasons the studio acts on. Reasons added with protocol 6 (Free Mode) reach earlier
//! guests as [`Error::Other`] ([`Error::for_protocol`]).
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Error {
    /// Another participant is changing the line (`editor.locked`).
    Locked { by: String },
    /// The host removed this participant from the room.
    Removed,
    /// The host no longer knows this guest: join again.
    Expired,
    /// The host runs a Dubline version that speaks another room protocol.
    Incompatible { host: String },
    /// The host does not know the request: it predates it.
    Unsupported,
    NothingToUndo,
    /// Undo or redo found the scene changed since the edit.
    Conflict,
    LineUnavailable,
    /// The line's active take changed while the take was recorded.
    TakeChanged,
    /// This operation belongs to a scene the host has since closed.
    SceneChanged,
    /// The active take cannot be archived until a previous take is unpinned.
    HistoryFull,
    /// Recording needs a claim on the role or the line.
    NotOwner,
    /// The take upload or its recording is malformed.
    InvalidTake,
    /// The Free track is gone or in the trash (protocol 6).
    TrackUnavailable,
    /// Another participant holds the Free track (protocol 6).
    TrackClaimed { by: String },
    /// Clips on one track would overlap (protocol 6).
    Overlap,
    /// The clip is gone (protocol 6).
    ClipUnavailable,
    /// The clip or track belongs to another participant (protocol 6).
    NotYours,
    /// The participant already records on another track (protocol 6).
    AlreadyRecording,
    /// Any other refusal, as the host worded it.
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Earlier versions read these exact texts.
        match self {
            Error::Locked { by } => write!(formatter, "editor.locked|{by}"),
            Error::Removed => formatter.write_str("You were removed from the room"),
            Error::Expired => formatter.write_str("Room session expired. Join again"),
            Error::Incompatible { host } => write!(formatter, "Incompatible Dubline room protocol (host {host})"),
            Error::Unsupported => formatter.write_str("The host does not support this request"),
            Error::NothingToUndo => formatter.write_str("No recent edits to undo"),
            Error::Conflict => formatter.write_str("The scene changed after your edit; nothing was undone"),
            Error::LineUnavailable => formatter.write_str("Line is unavailable"),
            Error::TakeChanged => formatter.write_str("The active take changed while you were recording"),
            Error::SceneChanged => formatter.write_str("The host switched scenes"),
            Error::HistoryFull => formatter.write_str("Unpin a previous take before replacing the active take"),
            Error::NotOwner => formatter.write_str("Claim this role or line before recording"),
            Error::InvalidTake => formatter.write_str("Invalid take upload"),
            Error::TrackUnavailable => formatter.write_str("Track is unavailable"),
            Error::TrackClaimed { by } => write!(formatter, "The track is held by {by}"),
            Error::Overlap => formatter.write_str("Clips on one track cannot overlap"),
            Error::ClipUnavailable => formatter.write_str("Clip is unavailable"),
            Error::NotYours => formatter.write_str("This belongs to another participant"),
            Error::AlreadyRecording => formatter.write_str("You are already recording on another track"),
            Error::Other(text) => formatter.write_str(text),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    /// The room's answer among the causes of `error`, if the host answered.
    pub fn find(error: &anyhow::Error) -> Option<&Error> {
        error.chain().find_map(|cause| cause.downcast_ref::<Error>())
    }

    /// The reason in the text-only answer of a host before protocol 5.
    pub fn from_text(text: &str) -> Self {
        let plain = [
            Error::Removed,
            Error::Expired,
            Error::NothingToUndo,
            Error::Conflict,
            Error::LineUnavailable,
            Error::TakeChanged,
            Error::SceneChanged,
            Error::HistoryFull,
            Error::NotOwner,
            Error::InvalidTake,
            Error::TrackUnavailable,
            Error::Overlap,
            Error::ClipUnavailable,
            Error::NotYours,
            Error::AlreadyRecording,
        ];
        if let Some(error) = plain.into_iter().find(|error| error.to_string() == text) {
            return error;
        }
        if let Some(by) = text.strip_prefix("editor.locked|") {
            return Error::Locked { by: by.to_owned() };
        }
        if let Some(by) = text.strip_prefix("The track is held by ") {
            return Error::TrackClaimed { by: by.to_owned() };
        }
        if let Some(host) = text.strip_prefix("Incompatible Dubline room protocol (host ").and_then(|rest| rest.strip_suffix(')')) {
            return Error::Incompatible { host: host.to_owned() };
        }
        match text {
            // The request decoder of a host that predates the request.
            _ if text.starts_with("unknown variant") => Error::Unsupported,
            "Invalid recording PCM" => Error::InvalidTake,
            _ => Error::Other(text.to_owned()),
        }
    }

    /// Whether the room will refuse the same take upload again: it is kept for the
    /// person to decide instead of being retried.
    pub fn keeps_take(&self) -> bool {
        matches!(
            self,
            Error::Removed
                | Error::LineUnavailable
                | Error::TakeChanged
                | Error::SceneChanged
                | Error::HistoryFull
                | Error::NotOwner
                | Error::InvalidTake
                | Error::TrackUnavailable
                | Error::TrackClaimed { .. }
                | Error::Overlap
                | Error::NotYours
        )
    }

    /// The reason as a guest of `protocol` can read it: reasons newer than its protocol
    /// travel as [`Error::Other`] with their text, which every guest decodes.
    pub fn for_protocol(self, protocol: u16) -> Self {
        // Keep the wire readable by earlier builds of protocol 6.
        if matches!(self, Error::SceneChanged | Error::HistoryFull) {
            return Error::Other(self.to_string());
        }
        let newer = matches!(
            self,
            Error::TrackUnavailable | Error::TrackClaimed { .. } | Error::Overlap | Error::ClipUnavailable | Error::NotYours | Error::AlreadyRecording
        );
        if newer && protocol < 6 { Error::Other(self.to_string()) } else { self }
    }

    pub(super) fn received(self) -> Self {
        match self {
            Error::Other(text) if text == Error::SceneChanged.to_string() => Error::SceneChanged,
            Error::Other(text) if text == Error::HistoryFull.to_string() => Error::HistoryFull,
            other => other,
        }
    }

    /// Whether this guest's place in the room is gone (join again, or not at all).
    pub fn ends_visit(&self) -> bool {
        matches!(self, Error::Removed | Error::Expired)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> Vec<Error> {
        vec![
            Error::Locked { by: "Bob".into() },
            Error::Removed,
            Error::Expired,
            Error::Incompatible { host: "2.0.0-dev.1".into() },
            Error::Unsupported,
            Error::NothingToUndo,
            Error::Conflict,
            Error::LineUnavailable,
            Error::TakeChanged,
            Error::SceneChanged,
            Error::HistoryFull,
            Error::NotOwner,
            Error::InvalidTake,
            Error::TrackUnavailable,
            Error::TrackClaimed { by: "Bob".into() },
            Error::Overlap,
            Error::ClipUnavailable,
            Error::NotYours,
            Error::AlreadyRecording,
            Error::Other("Timings are locked".into()),
        ]
    }

    #[test]
    fn texts_of_earlier_hosts_map_to_the_same_reasons() {
        for error in all() {
            let text = error.to_string();
            let read = Error::from_text(&text);
            // The generic text of an unsupported request is only ever written by this version.
            if error != Error::Unsupported {
                assert_eq!(read, error, "{text}");
            }
        }
        assert_eq!(Error::from_text("unknown variant `Open`, expected one of `Join`, `Poll`"), Error::Unsupported);
        assert_eq!(Error::from_text("Invalid recording PCM"), Error::InvalidTake);
        assert_eq!(Error::from_text("Room request failed: Line is unavailable"), Error::Other("Room request failed: Line is unavailable".into()));
    }

    #[test]
    fn reasons_survive_context_and_the_wire() -> anyhow::Result<()> {
        for error in all() {
            let wrapped = anyhow::Error::new(error.clone()).context("Sending the take");
            assert_eq!(Error::find(&wrapped), Some(&error));
            let encoded = serde_json::to_string(&error)?;
            assert_eq!(serde_json::from_str::<Error>(&encoded)?, error);
        }
        assert!(Error::find(&anyhow::anyhow!("Connection reset")).is_none());
        assert!(Error::TakeChanged.keeps_take() && !Error::Other("Switch to Dub mode to record".into()).keeps_take());
        assert!(Error::Expired.ends_visit() && !Error::Conflict.ends_visit());
        // Guests before protocol 6 cannot decode the Free reasons: they get the text.
        assert_eq!(Error::Overlap.for_protocol(5), Error::Other(Error::Overlap.to_string()));
        assert_eq!(Error::Overlap.for_protocol(6), Error::Overlap);
        assert_eq!(Error::Conflict.for_protocol(5), Error::Conflict);
        assert!(Error::Overlap.keeps_take() && Error::TrackClaimed { by: "Bob".into() }.keeps_take() && !Error::AlreadyRecording.keeps_take());
        Ok(())
    }
}
