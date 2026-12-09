use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

const MAX_WAV_BYTES: usize = 19_200_044;
const SPEECH_LANGUAGES: &[&str] = &[
    "ar", "bg", "cs", "da", "de", "el", "en", "es", "et", "fi", "fr", "hi", "hr", "hu", "id", "it",
    "ja", "ko", "lt", "lv", "nl", "pl", "pt", "ro", "ru", "sk", "sl", "sv", "tr", "uk", "vi",
];

fn u16_at(bytes: &[u8], index: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(index..index + 2)?.try_into().ok()?,
    ))
}

fn u32_at(bytes: &[u8], index: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(index..index + 4)?.try_into().ok()?,
    ))
}

fn is_wav(bytes: &[u8]) -> bool {
    bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE")
}

pub(super) fn transcription_wav(input: &Value) -> Result<Vec<u8>, String> {
    let encoded = &input["audio"];
    if encoded["__openrustBytes"]
        .as_str()
        .is_some_and(|base64| base64.len() > MAX_WAV_BYTES.div_ceil(3) * 4)
    {
        return Err("Voice audio has an invalid length.".into());
    }
    let wav = crate::js::bytes(encoded).ok_or("Voice audio is required.")?;
    if !(44..=MAX_WAV_BYTES).contains(&wav.len()) {
        return Err("Voice audio has an invalid length.".into());
    }
    if !is_wav(&wav)
        || wav.get(12..16) != Some(b"fmt ")
        || u32_at(&wav, 16) != Some(16)
        || u16_at(&wav, 20) != Some(1)
        || u16_at(&wav, 22) != Some(1)
        || u32_at(&wav, 24) != Some(16_000)
        || u16_at(&wav, 34) != Some(16)
        || wav.get(36..40) != Some(b"data")
        || u32_at(&wav, 40) != Some((wav.len() - 44) as u32)
    {
        return Err("Voice audio must be a 16 kHz mono PCM WAV file.".into());
    }
    Ok(wav)
}

pub(super) fn transcription_form(
    wav: &[u8],
    model: &str,
    language: Option<&str>,
) -> (String, Vec<u8>) {
    let boundary = format!("openrust-{}", uuid::Uuid::new_v4());
    let mut body = Vec::with_capacity(wav.len() + 512);
    body.extend_from_slice(format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
    ).as_bytes());
    body.extend_from_slice(wav);
    body.extend_from_slice(b"\r\n");
    let mut field =
        |name, value| {
            body.extend_from_slice(format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        ).as_bytes());
        };
    field("model", model);
    field("response_format", "json");
    if let Some(language) = language {
        field("language", language);
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

pub(super) fn speech_text(input: &Value) -> Result<&str, String> {
    let invalid = "Speech needs text and a known language.";
    let text = input["text"]
        .as_str()
        .filter(|text| !crate::js::trim(text).is_empty())
        .ok_or(invalid)?;
    if !input.get("language").is_some_and(|language| {
        language.is_null()
            || language
                .as_str()
                .is_some_and(|code| SPEECH_LANGUAGES.contains(&code))
    }) {
        return Err(invalid.into());
    }
    if crate::js::len(text) > 1000 {
        return Err("The speech text is too long.".into());
    }
    if input
        .get("voice")
        .is_some_and(|voice| !crate::voice_preferences::valid_speech_voice(voice))
    {
        return Err("Speech needs a known voice.".into());
    }
    Ok(text)
}

struct Format {
    code: u16,
    channels: u16,
    sample_rate: u32,
    bits: u16,
}

impl Format {
    fn read(chunk: &[u8]) -> Option<Self> {
        let code = u16_at(chunk, 0)?;
        Some(Self {
            code: if code == 0xfffe {
                u16_at(chunk, 24)?
            } else {
                code
            },
            channels: u16_at(chunk, 2)?,
            sample_rate: u32_at(chunk, 4)?,
            bits: u16_at(chunk, 14)?,
        })
    }

    fn mono(&self, samples: &[u8]) -> Option<Vec<u8>> {
        let width = match (self.code, self.bits) {
            (1, 16) => 2,
            (3, 32) => 4,
            _ => return None,
        };
        if !(1..=8).contains(&self.channels) || !(8000..=192_000).contains(&self.sample_rate) {
            return None;
        }
        let frame_width = width * usize::from(self.channels);
        let mut pcm = Vec::with_capacity(samples.len() / frame_width * 2);
        for frame in samples.chunks_exact(frame_width) {
            let sum = frame
                .chunks_exact(width)
                .map(|bytes| {
                    if width == 2 {
                        f64::from(i16::from_le_bytes([bytes[0], bytes[1]])) / 32_768.0
                    } else {
                        f64::from(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
                    }
                })
                .sum::<f64>();
            let sample = (sum / f64::from(self.channels)).clamp(-1.0, 1.0);
            let sample = (sample * 32_767.0 + 0.5).floor() as i16;
            pcm.extend_from_slice(&sample.to_le_bytes());
        }
        Some(pcm)
    }
}

pub(super) fn speech_pcm(wav: &[u8]) -> Option<Value> {
    if !is_wav(wav) {
        return None;
    }
    let mut offset = 12;
    let mut format: Option<Format> = None;
    while let Some(header) = wav.get(offset..offset + 8) {
        let length = u32_at(header, 4)? as usize;
        let start = offset + 8;
        let end = start.checked_add(length)?;
        match &header[..4] {
            b"fmt " if length >= 16 => format = Format::read(wav.get(start..end)?),
            b"data" => {
                let format = format?;
                let end = if length == 0 {
                    wav.len()
                } else {
                    end.min(wav.len())
                };
                let pcm = format.mono(wav.get(start..end)?)?;
                return Some(json!({
                    "pcm": {"__openrustBytes": STANDARD.encode(pcm)},
                    "sampleRate": format.sample_rate,
                }));
            }
            _ => {}
        }
        offset = end.checked_add(length % 2)?;
    }
    None
}
