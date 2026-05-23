use super::MODEL_AUDIO_CHANNELS;
use super::MODEL_AUDIO_SAMPLE_RATE;
use super::convert_pcm16;
use crate::app_event::AppEvent;
use crate::app_event_sender::AppEventSender;
use crate::legacy_core::config::Config;
use codex_app_server_protocol::AuthMode;
use codex_login::CodexAuth;
use codex_login::default_client::build_reqwest_client;
use codex_login::default_client::get_codex_user_agent;
use tracing::error;
use tracing::info;
use tracing::trace;

struct TranscriptionAuthContext {
    bearer_token: String,
    chatgpt_account_id: Option<String>,
    chatgpt_base_url: String,
}

pub struct RecordedAudio {
    pub data: Vec<i16>,
    pub sample_rate: u32,
    pub channels: u16,
}

pub fn transcribe_async(id: u64, audio: RecordedAudio, tx: AppEventSender) {
    std::thread::spawn(move || {
        const MIN_DURATION_SECONDS: f32 = 1.0;
        let duration_seconds = clip_duration_seconds(&audio);
        if duration_seconds < MIN_DURATION_SECONDS {
            let msg = format!(
                "recording too short ({duration_seconds:.2}s); minimum is {MIN_DURATION_SECONDS:.2}s"
            );
            info!("{msg}");
            tx.send(AppEvent::TranscriptionFailed { id });
            return;
        }

        let wav_bytes = encode_wav_normalized(&audio);

        let rt = match tokio::runtime::Runtime::new() {
            Ok(rt) => rt,
            Err(error) => {
                error!("failed to create tokio runtime: {error}");
                return;
            }
        };

        let tx2 = tx.clone();
        let id2 = id.clone();
        let result =
            rt.block_on(async move { transcribe_bytes(wav_bytes, duration_seconds).await });

        match result {
            Ok(text) => {
                tx2.send(AppEvent::TranscriptionComplete { id: id2, text });
                info!("voice transcription succeeded");
            }
            Err(error) => {
                error!("voice transcription error: {error}");
                tx.send(AppEvent::TranscriptionFailed { id });
            }
        }
    });
}

fn clip_duration_seconds(audio: &RecordedAudio) -> f32 {
    let total_samples = audio.data.len() as f32;
    let samples_per_second = (audio.sample_rate as f32) * (audio.channels as f32);
    if samples_per_second > 0.0 {
        total_samples / samples_per_second
    } else {
        0.0
    }
}

fn encode_wav_normalized(audio: &RecordedAudio) -> Vec<u8> {
    let converted;
    let (channels, sample_rate, segment) =
        if audio.channels == MODEL_AUDIO_CHANNELS && audio.sample_rate == MODEL_AUDIO_SAMPLE_RATE {
            (audio.channels, audio.sample_rate, audio.data.as_slice())
        } else {
            converted = convert_pcm16(
                &audio.data,
                audio.sample_rate,
                audio.channels,
                MODEL_AUDIO_SAMPLE_RATE,
                MODEL_AUDIO_CHANNELS,
            );
            (
                MODEL_AUDIO_CHANNELS,
                MODEL_AUDIO_SAMPLE_RATE,
                converted.as_slice(),
            )
        };

    let mut peak: i16 = 0;
    for &sample in segment {
        let abs = sample.unsigned_abs();
        if abs > peak.unsigned_abs() {
            peak = sample;
        }
    }
    let peak_abs = (peak as i32).unsigned_abs() as i32;
    let target = (i16::MAX as f32) * 0.9;
    let gain = if peak_abs > 0 {
        target / (peak_abs as f32)
    } else {
        1.0
    };

    let mut normalized = Vec::with_capacity(segment.len());
    for &sample in segment {
        let sample = ((sample as f32) * gain)
            .round()
            .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        normalized.push(sample);
    }
    encode_pcm16_wav(&normalized, sample_rate, channels)
}

fn encode_pcm16_wav(samples: &[i16], sample_rate: u32, channels: u16) -> Vec<u8> {
    const BITS_PER_SAMPLE: u16 = 16;
    const PCM_FORMAT: u16 = 1;
    let bytes_per_sample = BITS_PER_SAMPLE / 8;
    let block_align = channels.saturating_mul(bytes_per_sample);
    let byte_rate = sample_rate.saturating_mul(u32::from(block_align));
    let data_len = samples.len().saturating_mul(usize::from(bytes_per_sample)) as u32;
    let riff_len = 36u32.saturating_add(data_len);

    let mut wav = Vec::with_capacity(44usize.saturating_add(data_len as usize));
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_len.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&PCM_FORMAT.to_le_bytes());
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

fn normalize_chatgpt_base_url(input: &str) -> String {
    let mut base_url = input.to_string();
    while base_url.ends_with('/') {
        base_url.pop();
    }
    if (base_url.starts_with("https://chatgpt.com")
        || base_url.starts_with("https://chat.openai.com"))
        && !base_url.contains("/backend-api")
    {
        base_url = format!("{base_url}/backend-api");
    }
    base_url
}

async fn resolve_auth() -> Result<TranscriptionAuthContext, String> {
    let config = Config::load_default_with_cli_overrides(Vec::new())
        .await
        .map_err(|e| format!("failed to load config: {e}"))?;

    let auth = CodexAuth::from_auth_storage(
        &config.codex_home,
        config.cli_auth_credentials_store_mode,
        Some(&config.chatgpt_base_url),
        config.auth_keyring_backend_kind(),
    )
    .await
    .map_err(|e| format!("failed to read auth configuration: {e}"))?
    .ok_or_else(|| "No ChatGPT auth is configured; please run `codex login`".to_string())?;
    if auth.auth_mode() != AuthMode::Chatgpt {
        return Err(
            "voice transcription requires ChatGPT auth; please run `codex login`".to_string(),
        );
    }

    let token = auth
        .get_token()
        .map_err(|e| format!("failed to get auth token: {e}"))?;

    Ok(TranscriptionAuthContext {
        bearer_token: token,
        chatgpt_account_id: auth.get_account_id(),
        chatgpt_base_url: normalize_chatgpt_base_url(&config.chatgpt_base_url),
    })
}

async fn transcribe_bytes(wav_bytes: Vec<u8>, duration_seconds: f32) -> Result<String, String> {
    let auth = resolve_auth().await?;
    let client = build_reqwest_client();
    let audio_bytes = wav_bytes.len();

    let part = reqwest::multipart::Part::bytes(wav_bytes)
        .file_name("audio.wav")
        .mime_str("audio/wav")
        .map_err(|e| format!("failed to set mime: {e}"))?;

    let form = reqwest::multipart::Form::new().part("file", part);
    let endpoint = format!("{}/transcribe", auth.chatgpt_base_url);
    let mut request = client
        .post(&endpoint)
        .bearer_auth(&auth.bearer_token)
        .multipart(form)
        .header("User-Agent", get_codex_user_agent());
    if let Some(account_id) = auth.chatgpt_account_id {
        request = request.header("ChatGPT-Account-Id", account_id);
    }

    let audio_kib = audio_bytes as f32 / 1024.0;
    trace!(
        "sending transcription request: endpoint={} duration={:.2}s audio={:.1}KiB",
        endpoint, duration_seconds, audio_kib
    );

    let response = request
        .send()
        .await
        .map_err(|e| format!("transcription request failed: {e}"))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response
            .text()
            .await
            .unwrap_or_else(|_| "<failed to read body>".to_string());
        return Err(format!("transcription failed: {status} {body}"));
    }

    let value: serde_json::Value = response
        .json()
        .await
        .map_err(|e| format!("failed to parse json: {e}"))?;
    let text = value
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    if text.is_empty() {
        Err("empty transcription result".to_string())
    } else {
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::RecordedAudio;
    use super::encode_wav_normalized;
    use pretty_assertions::assert_eq;

    #[test]
    fn encode_wav_normalized_outputs_24khz_mono_audio() {
        let audio = RecordedAudio {
            data: vec![1000, -1000, 2000, -2000],
            sample_rate: 48_000,
            channels: 2,
        };

        let wav = encode_wav_normalized(&audio);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(u16::from_le_bytes([wav[20], wav[21]]), 1);
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1);
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            24_000
        );
        assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]), 2);
        assert_eq!(i16::from_le_bytes([wav[44], wav[45]]), 0);
    }
}
