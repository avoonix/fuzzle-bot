use chrono::{DateTime, TimeDelta, Utc};
use env::{Clock, Env, testing::TestEnv};

use super::*;

const TOO_MANY: &str =
    r#"{"ok":false,"error_code":429,"description":"Too Many Requests: retry after 5","parameters":{"retry_after":5}}"#;
const SENT: &str = r#"{"ok":true,"result":{"message_id":7,"chat":{"id":1,"type":"private"},"date":0}}"#;

fn client(responses: &[&'static str]) -> (TestEnv, Client<TestEnv>) {
    let env = TestEnv::default();
    for response in responses {
        env.respond(200, *response);
    }
    (env.clone(), Client::new(env, "https://api.test", "token"))
}

#[tokio::test]
async fn retries_after_429() {
    let (env, client) = client(&[TOO_MANY, TOO_MANY, SENT]);
    let start = env.clock().now();
    let message = client
        .send_sticker(ChatId(1), TelegramFileId("file".into()))
        .await
        .expect("sent");
    assert_eq!(message.message_id, MessageId(7));
    assert_eq!(env.clock().now() - start, TimeDelta::seconds(10));
    assert_eq!(env.take_requests()[0].url, "https://api.test/bottoken/sendSticker");
}

#[tokio::test]
async fn gives_up_after_three_retries() {
    let (_, client) = client(&[TOO_MANY; 4]);
    let error = client
        .send_sticker(ChatId(1), TelegramFileId("file".into()))
        .await
        .expect_err("error answer");
    assert_eq!(error.to_string(), "sendSticker failed: Too Many Requests: retry after 5");
}

#[test]
fn limiter_spaces_messages() {
    let mut limiter = Limiter::default();
    let now = DateTime::<Utc>::default() + TimeDelta::days(1);
    let ms = TimeDelta::milliseconds;
    assert_eq!(limiter.reserve(ChatId(1), now), now);
    assert_eq!(limiter.reserve(ChatId(1), now), now + ms(1000));
    assert_eq!(limiter.reserve(ChatId(2), now), now + ms(66));
    assert_eq!(limiter.reserve(ChatId(-5), now), now + ms(99));
    assert_eq!(limiter.reserve(ChatId(-5), now), now + ms(3099));
    assert_eq!(limiter.reserve(ChatId(1), now + ms(5000)), now + ms(5000));
}

#[tokio::test]
async fn reads_sticker_sets_and_downloads_files() {
    let set = r#"{"ok":true,"result":{"name":"Foxes","title":"Foxes","sticker_type":"regular","stickers":[
        {"file_id":"f1","file_unique_id":"u1","type":"regular","width":512,"height":512,"is_animated":false,"is_video":true,
         "thumbnail":{"file_id":"t1","file_unique_id":"tu1","width":128,"height":128},"emoji":"🦊","set_name":"Foxes"}]}}"#;
    let file = r#"{"ok":true,"result":{"file_id":"f1","file_unique_id":"u1","file_size":3,"file_path":"stickers/file_0.webm"}}"#;
    let (env, client) = client(&[set, file]);
    env.respond(200, "abc");
    let set = client.get_sticker_set("Foxes").await.expect("set");
    assert!(set.is_regular() && !set.stickers[0].is_raster());
    assert_eq!(set.stickers[0].thumbnail.as_ref().expect("thumbnail").file_id.0, "t1");
    let file = client.get_file(TelegramFileId("f1".into())).await.expect("file");
    assert_eq!(
        &client
            .download(file.file_path.as_deref().expect("file path"))
            .await
            .expect("download")[..],
        b"abc"
    );
    let urls: Vec<String> = env.take_requests().into_iter().map(|r| r.url).collect();
    assert_eq!(urls[2], "https://api.test/file/bottoken/stickers/file_0.webm");
}

#[tokio::test]
async fn tells_invalid_sets_and_files() {
    let (_, client) = client(&[
        r#"{"ok":false,"error_code":400,"description":"Bad Request: STICKERSET_INVALID"}"#,
        r#"{"ok":false,"error_code":400,"description":"Bad Request: wrong file_id or the file is temporarily unavailable"}"#,
    ]);
    assert!(
        client
            .get_sticker_set("Gone")
            .await
            .expect_err("gone")
            .is_sticker_set_invalid()
    );
    assert!(
        client
            .get_file(TelegramFileId("broken".into()))
            .await
            .expect_err("broken")
            .is_wrong_file_id()
    );
}

#[tokio::test]
async fn cuts_sticker_keywords_at_64_characters() {
    let (env, client) = client(&[r#"{"ok":true,"result":true}"#]);
    let keywords = vec!["a".repeat(30), "b".repeat(30), "c".repeat(30)];
    let sticker = InputSticker::new(TelegramFileId("f1".into()), StickerFormat::Video, "🦊", &keywords);
    client
        .create_new_sticker_set(UserId::try_from(5).expect("user id"), "foxes_by_bot", "Foxes", sticker)
        .await
        .expect("created");
    let body: serde_json::Value =
        serde_json::from_slice(&env.take_requests()[0].body.as_ref().expect("body").bytes).expect("JSON body");
    assert_eq!(
        body,
        serde_json::json!({"user_id": 5, "name": "foxes_by_bot", "title": "Foxes", "stickers": [
            {"sticker": "f1", "format": "video", "emoji_list": ["🦊"], "keywords": [keywords[0], keywords[1]]}]})
    );
}
