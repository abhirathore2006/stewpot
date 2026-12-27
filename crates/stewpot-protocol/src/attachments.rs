//! Pictures and PDFs that go with a message (ATT-1).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::SessionId;

/// Most files in one message.
pub const MAX_FILES: usize = 10;
/// Most bytes of all files in one message.
pub const MAX_MESSAGE_BYTES: usize = 10 << 20;
/// Most bytes of a picture.
pub const MAX_PICTURE_BYTES: usize = 5 << 20;
/// Most pixels on the longer side of a picture.
pub const MAX_PICTURE_SIDE: u32 = 8000;
/// Most bytes of a PDF.
pub const MAX_PDF_BYTES: usize = 10 << 20;

/// A file that a client sends with a message. What it is, the server finds out from its content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttachmentInput {
    /// A name to show, such as `shot.png`. Not a path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The content: PNG, JPEG, GIF, WebP or PDF, in base64.
    pub data: String,
}

/// A file that went with a message. The content is kept with the session; `attachment/read` has it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Attachment {
    /// SHA-256 of the content that is kept, in hex.
    pub id: String,
    /// Its name.
    pub name: String,
    /// What the content is: `image/png`, `image/jpeg`, `image/gif`, `image/webp` or `application/pdf`.
    pub media_type: String,
    /// Bytes.
    pub size: u64,
    /// Width of a picture, in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Height of a picture, in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Pages of a PDF.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,
    /// SHA-256 of the text of a PDF, which is kept next to it. It is `id` itself when only the masked text is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Bytes of that text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_size: Option<u64>,
    /// What the user should know, such as that a part of the text could not be read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl Attachment {
    /// Whether it is a picture; otherwise it is a PDF.
    pub fn is_picture(&self) -> bool {
        self.media_type.starts_with("image/")
    }

    /// For people: `photo.jpg, 640x480, 32 KB`.
    pub fn describe(&self) -> String {
        let more = match (self.width, self.height, self.pages) {
            (Some(w), Some(h), _) => format!(", {w}x{h}"),
            (.., Some(1)) => ", 1 page".into(),
            (.., Some(n)) => format!(", {n} pages"),
            _ => String::new(),
        };
        format!("{}{more}, {} KB", self.name, self.size.div_ceil(1024))
    }
}

/// `attachment/read` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttachmentReadParams {
    /// Session.
    pub session_id: SessionId,
    /// `id` of the attachment.
    pub id: String,
}

/// `attachment/read` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttachmentReadResult {
    /// The file, as in the event of its message.
    pub info: Attachment,
    /// Its content, in base64.
    pub data: String,
}
