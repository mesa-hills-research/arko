//! Run an ignored test locally with OPENAI_LIVE_VIDEO set to a small clip.
//! Each test makes one billable Responses call, plus one if it tests replay.

use arko_ai::image_store::{ImageStore, with_image_store};
use arko_ai::providers::{ProviderClient, openai::OpenAIClient};
use arko_ai::{
    Content, Conversation, GenerationConfig, Media, Model, OpenAIEffort, OpenAIRequestHook,
    ReasoningArtifact, ReasoningConfig, Recording,
};
use serde_json::Value;
use std::sync::{Arc, OnceLock};

// Remember only the ID of this request's upload so we can remove it even
// when the model rejects the video.
#[derive(Default)]
struct Upload(OnceLock<String>);

impl OpenAIRequestHook for Upload {
    fn prepare(&self, _: &str, _: &mut reqwest::header::HeaderMap, body: &mut Value) {
        assert_eq!(body["max_output_tokens"], 256);
        for item in body["input"].as_array().unwrap() {
            for part in item["content"].as_array().into_iter().flatten() {
                if part["type"] == "input_video_reference" {
                    let id = part["file_id"].as_str().unwrap();
                    assert!(
                        id.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                    );
                    assert_eq!(self.0.get_or_init(|| id.to_owned()), id);
                }
            }
        }
    }
}

#[test]
fn preparing_the_same_request_twice_keeps_one_upload_to_delete() {
    let upload = Upload::default();
    let mut body = serde_json::json!({
        "max_output_tokens": 256,
        "input": [{"content": [{"type": "input_video_reference", "file_id": "file-1"}]}]
    });
    for _ in 0..2 {
        upload.prepare("", &mut reqwest::header::HeaderMap::new(), &mut body);
    }
    assert_eq!(upload.0.get().unwrap(), "file-1");
}

// Simulate losing one frame file between turns. Use the normal save and
// restore code so OpenAI gets whatever a resumed session would send.
#[derive(Default)]
struct MissingFrame(OnceLock<()>);

impl ImageStore for MissingFrame {
    fn save(&self, data: &str, _: &str) -> Result<String, String> {
        Ok(data.to_owned())
    }
    fn load(&self, data: &str, mime: &str) -> Result<String, String> {
        if mime.starts_with("image/") && self.0.set(()).is_ok() {
            return Err("Frame missing".into());
        }
        Ok(data.to_owned())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Check {
    Container,
    Replay,
    SoundAndMissingFrame,
}

#[expect(
    clippy::disallowed_macros,
    reason = "Standalone test without a terminal UI"
)]
async fn request(key: &str, conversation: &Conversation) -> arko_ai::providers::GenerationResponse {
    let upload = Arc::new(Upload::default());
    let config = GenerationConfig::default()
        .with_reasoning(ReasoningConfig::openai(OpenAIEffort::Low, false))
        .with_max_tokens(256);
    let response = OpenAIClient::new(key)
        .with_request_hook(Some(upload.clone()))
        .generate_text(conversation, &config)
        .await;
    if let Some(id) = upload.0.get() {
        let deletion = arko_ai::providers::http_client()
            .delete(format!("https://api.openai.com/v1/files/{id}"))
            .bearer_auth(key)
            .send()
            .await
            .unwrap();
        println!("Deleted test upload. HTTP {}", deletion.status());
        assert!(deletion.status().is_success());
    }
    let reply = response.unwrap_or_else(|err| {
        let why = err.to_string();
        if why.contains("sk-") || why.contains(key) {
            panic!("The OpenAI request failed. Check the key.");
        }
        panic!("{}", why.chars().take(500).collect::<String>());
    });
    println!("Response: {}", reply.text());
    assert!(!reply.text().trim().is_empty());
    reply
}

#[expect(
    clippy::disallowed_macros,
    reason = "Standalone test without a terminal UI"
)]
async fn check_video(check: Check) {
    let Some(path) = std::env::var_os("OPENAI_LIVE_VIDEO") else {
        eprintln!("Skipped. Set OPENAI_LIVE_VIDEO to a small clip.");
        return;
    };
    let key =
        tokio::task::spawn_blocking(|| arko::Env::for_folder(None, false).var("OPENAI_API_KEY"))
            .await
            .unwrap();
    let Some(key) = key else {
        eprintln!("Skipped. No OpenAI API key in the environment or Arko's keyring.");
        return;
    };
    let bytes = std::fs::read(&path).unwrap();
    assert!(bytes.len() < 1024 * 1024);
    let (kind, mime) = arko_ai::media::Kind::sniff(&bytes, &path.to_string_lossy()).unwrap();
    assert_eq!(kind, arko_ai::media::Kind::Video);
    let video = Recording::from_bytes(&bytes, mime).unwrap();
    let prompt = match check {
        Check::SoundAndMissingFrame => {
            "Watch and listen to this entire video, including the soundtrack. In one sentence describe the motion, count the distinct sounds, and give their pitches in order from the start, using relative terms."
        }
        _ => {
            "Watch this short video. In one sentence, describe the shape, colors and direction of motion."
        }
    };
    println!("Request: {mime}, {} bytes. {prompt}", bytes.len());
    let mut conversation = Conversation::new(Model::openai_gpt_6_3_astra());
    conversation.add_user_message_with_contents(vec![
        Content::Video(Media::Recording(video)),
        Content::Text(prompt.into()),
    ]);
    let mut response = request(&key, &conversation).await;
    let artifact = response.message.reasoning_artifact.as_mut().unwrap();
    let ReasoningArtifact::OpenAIOutputItems { items } = artifact else {
        panic!("No output items to replay");
    };
    let mut frame_count = 0;
    let mut has_audio = false;
    for item in items
        .iter()
        .filter(|item| item["type"] == "video_read_call_output")
    {
        let frames = item["output"]["frames"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let urls = frames.iter().filter(|f| f["image_url"].is_string()).count();
        frame_count += urls;
        let audio = item["output"]["audio"]["audio_url"]
            .as_str()
            .map_or(0, str::len);
        has_audio |= audio > 0;
        if urls == 0
            && audio == 0
            && let Some(error) = item["output"]
                .as_str()
                .filter(|text| !text.contains("sk-") && !text.contains(&key))
        {
            println!(
                "Empty read: {}",
                error.chars().take(500).collect::<String>()
            );
        }
        println!(
            "{urls} frame URLs for {} frames. Audio URL length: {audio}",
            frames.len()
        );
    }
    assert!(frame_count > 0, "No frames to replay");
    if check == Check::Container {
        return;
    }
    if check == Check::SoundAndMissingFrame {
        assert!(has_audio, "No soundtrack in this read");
        let before = items.len();
        *artifact = with_image_store(Arc::new(MissingFrame::default()), || {
            serde_json::from_value(serde_json::to_value(&*artifact).unwrap()).unwrap()
        });
        let ReasoningArtifact::OpenAIOutputItems { items } = artifact else {
            panic!()
        };
        assert_eq!(before, items.len() + 2);
        println!(
            "Removed one call/output pair after losing a frame. {} items remain.",
            items.len()
        );
    }
    let question = "Which side does it start on? One word.";
    conversation
        .add_assistant_message_from_response(response)
        .add_user_message(question);
    println!("Replay request: {question}");
    request(&key, &conversation).await;
}

#[tokio::test]
#[ignore = "uses the local OpenAI API key and uploads a small video twice"]
async fn astra_reads_video_and_replays_it() {
    check_video(Check::Replay).await;
}

#[tokio::test]
#[ignore = "uses the local OpenAI API key and uploads a small video"]
async fn astra_reads_the_container() {
    check_video(Check::Container).await;
}

#[tokio::test]
#[ignore = "uses the local OpenAI API key and uploads a small video with audio twice"]
async fn astra_hears_video_and_continues_after_losing_a_frame() {
    check_video(Check::SoundAndMissingFrame).await;
}
