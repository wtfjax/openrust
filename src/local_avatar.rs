//! A versioned local image stored with its owning profile or server identity.

use crate::agent_duplicate::{AVATAR_BYTES, valid_image};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(crate) type AvatarResponse = (u16, Option<String>, Vec<u8>);

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub(crate) struct LocalAvatar {
    mime: String,
    base64: String,
    version: String,
}

impl LocalAvatar {
    pub(crate) fn from_ipc(value: &Value) -> Result<Self, String> {
        const INVALID: &str = "Choose a valid PNG, JPEG, or WebP image up to 512 KB.";
        let mime = value["mimeType"].as_str().ok_or(INVALID)?;
        if !value["bytes"]["__openrustBytes"]
            .as_str()
            .is_some_and(|data| data.len() <= AVATAR_BYTES.div_ceil(3) * 4)
        {
            return Err(INVALID.into());
        }
        let bytes = crate::js::bytes(&value["bytes"]).ok_or(INVALID)?;
        if !valid_image(mime, &bytes) {
            return Err(INVALID.into());
        }
        Ok(Self {
            mime: mime.to_owned(),
            base64: STANDARD.encode(&bytes),
            version: format!("{:x}", Sha256::digest(&bytes)),
        })
    }

    pub(crate) fn url(&self, path: &str) -> String {
        let origin = if cfg!(windows) {
            "http://openbot-avatar.localhost"
        } else {
            "openbot-avatar://localhost"
        };
        format!("{origin}{path}?v={}", self.version)
    }

    pub(crate) fn serve(
        uri: &str,
        path: &str,
        load: impl FnOnce() -> Option<Self>,
    ) -> Option<AvatarResponse> {
        let url = url::Url::parse(uri).ok()?;
        if url.path() != path {
            return None;
        }
        let not_found = || Some((404, None, b"Not found".to_vec()));
        let Some(image) = load() else {
            return not_found();
        };
        if !url
            .query_pairs()
            .any(|(key, value)| key == "v" && value == image.version)
        {
            return not_found();
        }
        match STANDARD.decode(&image.base64) {
            Ok(bytes) if valid_image(&image.mime, &bytes) => Some((200, Some(image.mime), bytes)),
            _ => not_found(),
        }
    }
}
