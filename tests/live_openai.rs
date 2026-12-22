//! Opt-in check of the transcription transport against the real OpenAI API.
//!
//! ```text
//! cargo test --test live_openai -- --ignored --nocapture
//! ```
//!
//! Uses the API key saved in Shama's Setup window; macOS may ask whether the test
//! program is allowed to read it. The clips are WebM/Opus, which is what Chrome
//! records and which OpenAI's documentation does not mention by codec.

use std::sync::Arc;

use shama::audio::UploadFormat;
use shama::backends::openai::{OpenAiTranscription, TranscriptionPolicy};
use shama::backends::{AudioBytes, TranscriptionBackend, TranscriptionContext};
use shama::bootstrap::OsKeychainReader;
use shama::domain::field::{Field, FieldFormat};
use shama::domain::speech::heard_speech;
use shama::prompts::field::build_transcription_prompt;
use tokio_util::sync::CancellationToken;

async fn transcribe(clip: &str, keywords: &[&str]) -> String {
    let path = format!("{}/tests/fixtures/audio/{clip}", env!("CARGO_MANIFEST_DIR"));
    let backend = OpenAiTranscription::new(String::new(), TranscriptionPolicy::default())
        .unwrap()
        .with_keychain(
            Arc::new(OsKeychainReader),
            std::env::var("OPENAI_API_KEY").ok(),
        );
    let prompt = build_transcription_prompt(&Field {
        label: "Session name".into(),
        format: FieldFormat::Title,
    });
    let keywords: Vec<String> = keywords.iter().map(|k| k.to_string()).collect();
    let heard = backend
        .transcribe(
            AudioBytes(std::fs::read(path).unwrap()),
            &TranscriptionContext {
                prompt: Some(&prompt),
                keywords: &keywords,
                audio_format: UploadFormat::from_filename(clip).unwrap(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .0;
    println!("{clip}: {heard:?}");
    heard
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "calls OpenAI"]
async fn browser_recordings_are_transcribed_and_quiet_ones_are_not_speech() {
    let (spoken, silence, noise) = tokio::join!(
        transcribe("rename-session.webm", &["auth token refresh", "Zod"]),
        transcribe("silence.webm", &["auth token refresh", "Zod"]),
        transcribe("noise.webm", &["auth token refresh", "Zod"]),
    );
    let spoken = spoken.to_lowercase();
    assert!(
        spoken.contains("auth token refresh") && spoken.contains("zod"),
        "{spoken}"
    );
    assert!(!heard_speech(&silence), "silence became {silence:?}");
    assert!(!heard_speech(&noise), "noise became {noise:?}");
}
