//! Run locally with OPENAI_LIVE_VIDEO set to a small WebM clip. This makes
//! two billable Responses requests, including one replay with a fresh upload.

use arko_ai::providers::{ProviderClient, openai::OpenAIClient};
use arko_ai::{
    Content, Conversation, GenerationConfig, Media, Model, ReasoningArtifact, Recording,
};

#[tokio::test]
#[ignore = "uses the local OpenAI API key and uploads a small WebM clip twice"]
async fn astra_reads_video_and_replays_it() {
    let Some(path) = std::env::var_os("OPENAI_LIVE_VIDEO") else {
        eprintln!("Skipped. Set OPENAI_LIVE_VIDEO to a small WebM clip.");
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
    let video = Recording::from_reader(
        std::fs::File::open(path).unwrap(),
        "video/webm",
        1024 * 1024,
    )
    .unwrap();
    let mut conversation = Conversation::new(Model::openai_gpt_6_3_astra());
    conversation.add_user_message_with_contents(vec![
        Content::Video(Media::Recording(video)),
        Content::Text("Watch this short video. In one sentence, describe the shape, colors and direction of motion.".into()),
    ]);
    let config = GenerationConfig::default().with_max_tokens(512);
    let response = OpenAIClient::new(&key)
        .generate_text(&conversation, &config)
        .await
        .unwrap_or_else(|err| {
            let why = err.to_string();
            if why.contains("sk-") || why.contains(&key) {
                panic!("The OpenAI request failed. Check the key.");
            }
            panic!("{}", why.chars().take(500).collect::<String>());
        });
    println!("{}", response.text());
    let Some(ReasoningArtifact::OpenAIOutputItems { items }) = &response.message.reasoning_artifact
    else {
        panic!("No output items to replay");
    };
    let mut reads = 0;
    for item in items
        .iter()
        .filter(|item| item["type"] == "video_read_call_output")
    {
        reads += 1;
        let frames = item["output"]["frames"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let urls = frames.iter().filter(|f| f["image_url"].is_string()).count();
        let audio = item["output"]["audio"]["audio_url"].is_string();
        println!(
            "{urls} frame URLs for {} frames. Audio URL present: {audio}",
            frames.len()
        );
    }
    assert!(reads > 0, "No completed video reads to replay");
    conversation
        .add_assistant_message_from_response(response)
        .add_user_message("Which side does it start on? One word.");
    let replay = OpenAIClient::new(&key)
        .generate_text(&conversation, &config)
        .await
        .unwrap_or_else(|err| {
            let why = err.to_string();
            if why.contains("sk-") || why.contains(&key) {
                panic!("The OpenAI request failed. Check the key.");
            }
            panic!("{}", why.chars().take(500).collect::<String>());
        });
    println!("Replay: {}", replay.text());
}
