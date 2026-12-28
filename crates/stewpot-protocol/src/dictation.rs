//! Speaking instead of typing (DIC-1).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Most bytes of one recording.
pub const MAX_BYTES: usize = 10 << 20;
/// Most seconds of one recording.
pub const MAX_SECONDS: u64 = 300;

/// Who turns speech into text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DictationBy {
    /// Nobody: it is not set up, or the administrator forbids it.
    #[default]
    Nobody,
    /// A program on the computer that runs Stewpot.
    Program,
    /// A server that the user named.
    Server,
    /// The program of a plugin (PLG-16).
    Plugin,
}

/// `dictation/get` result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DictationGetResult {
    /// Who turns speech into text, as the settings say. Whether it is possible now is in `why`.
    pub by: DictationBy,
    /// The name of the program, or the host of the server. Tell the person before sound goes there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// The model that the server is asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Whether the sound stays on the computer that runs Stewpot.
    #[serde(default)]
    pub local: bool,
    /// The language that is spoken, such as `en`, when the settings name one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// The name of the computer that runs Stewpot. The sound goes there in any case, and an address such as
    /// `localhost` does not say which one that is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer: Option<String>,
    /// Why it is not possible now, and what to do. It is there with `nobody`, and also when the settings name
    /// somebody who cannot do it now. Then use nobody else instead: the settings chose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The administrator forbids it, or the settings cannot be read. Do not use another service instead.
    #[serde(default)]
    pub forbidden: bool,
    /// Most bytes of one recording.
    pub max_bytes: u64,
    /// Most seconds of one recording.
    pub max_seconds: u64,
}

/// `dictation/transcribe` parameters.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DictationTranscribeParams {
    /// The sound: WAV, FLAC, Ogg (Opus or Vorbis) or MP3, in base64. Its content says which.
    pub data: String,
    /// The language that is spoken, such as `en` or `de-DE`. Otherwise the one in the settings counts, and
    /// without one the program or server finds out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Where the person agreed that the sound goes: `to` of `dictation/get`. It is refused when the settings
    /// say another place by now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

// What somebody said is in no log, also not by accident.
impl std::fmt::Debug for DictationTranscribeParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DictationTranscribeParams").field("bytes", &self.data.len()).field("language", &self.language).field("to", &self.to).finish()
    }
}

/// `dictation/transcribe` result.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DictationTranscribeResult {
    /// The words, on one line, for the message box. Never send them by themselves. Empty when nothing was heard.
    pub text: String,
}

impl std::fmt::Debug for DictationTranscribeResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DictationTranscribeResult").field("characters", &self.text.chars().count()).finish()
    }
}
