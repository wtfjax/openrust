use super::*;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread;

fn configured(address: &str, key: Option<&str>) -> Value {
    json!({
        "server": {
            "address": address,
            "apiKey": key,
            "routes": {
                "dictation": true,
                "speech": true,
                "transcriptionModel": "whisper-test",
                "speechModel": "test-tts",
                "voice": "test-voice",
            },
        },
    })
}

#[cfg(windows)]
#[test]
fn credential_persists_only_on_the_same_origin_and_configuration_can_be_cleared() {
    let home = tempfile::tempdir().unwrap();
    let db_file = home.path().join("db.sqlite");
    let store = Store::open(&db_file).unwrap();
    let original = "http://127.0.0.1:8080/v1";
    let key = "fake-key-for-test";
    let public = save(&store, &configured(original, Some(key))).unwrap();
    assert_eq!(public["hasApiKey"], true);
    assert!(public.get("apiKey").is_none());
    let raw = Store::setting_in(&store.db(), SETTINGS).unwrap().unwrap();
    assert!(!raw.contains(key));
    drop(store);

    let store = Store::open(&db_file).unwrap();
    let changed_path = configured("http://127.0.0.1:8080/v2", None);
    assert_eq!(save(&store, &changed_path).unwrap()["hasApiKey"], true);
    let saved = load(&store.db()).unwrap().unwrap();
    assert_eq!(saved.key().unwrap().as_deref(), Some(key));
    let mut invalid = changed_path.clone();
    invalid["server"]["routes"]["voice"] = Value::Null;
    assert!(save(&store, &invalid).is_err());
    assert_eq!(load(&store.db()).unwrap().unwrap().public(), saved.public());
    let changed_origin = configured("http://127.0.0.1:9090/v2", None);
    assert_eq!(save(&store, &changed_origin).unwrap()["hasApiKey"], false);
    assert!(save(&store, &json!({"server": null})).unwrap().is_null());
    assert!(load(&store.db()).unwrap().is_none());
}

#[test]
fn preparing_the_configured_route_can_read_other_settings() {
    let store = Store::memory();
    assert!(prepare(&store, || panic!("dictation is off")).is_err());
    save(&store, &configured("http://127.0.0.1:8080/v1", None)).unwrap();
    let result = prepare(&store, || {
        let settings = load(&store.db())?.unwrap();
        assert!(settings.routes.dictation);
        Ok(json!({"modelId": "whisper-turbo"}))
    })
    .unwrap();
    assert_eq!(
        result,
        json!({
            "modelId": "whisper-turbo", "phase": "ready", "progress": 100, "message": null
        })
    );
}

fn exchange_fixture(
    listener: TcpListener,
    interact: impl Fn(String, Vec<u8>) -> (&'static str, Vec<u8>) + Send + 'static,
    requests: usize,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        for _ in 0..requests {
            let (mut connection, _) = listener.accept().unwrap();
            connection
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut connection);
            let mut headers = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse::<usize>().unwrap();
                }
                headers.push_str(&line);
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let (status, response) = interact(headers, body);
            write!(
                connection,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                response.len()
            )
            .unwrap();
            connection.write_all(&response).unwrap();
        }
    })
}

#[test]
fn discovery_checks_model_and_voice_lists_and_returns_authentication_errors() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/v1/", listener.local_addr().unwrap());
    let server = exchange_fixture(
        listener,
        |headers, _| {
            let path = headers.split_whitespace().nth(1).unwrap();
            match path {
            "/v1/models" if headers.to_ascii_lowercase().contains("authorization: bearer fake") => (
                "200 OK",
                br#"{"data":[{"id":" whisper-test "},{"id":"whisper-test"},{"id":"gpt-4o-realtime-preview"},{"id":"test-tts"}]}"#.to_vec(),
            ),
            "/v1/audio/voices" => ("404 Not Found", Vec::new()),
            "/v1/audio/speech/voices" => ("200 OK", br#"{"voices":[{"voice_id":"test-voice"},"test-voice"]}"#.to_vec()),
            "/v1/models" => ("401 Unauthorized", b"untrusted server error".to_vec()),
            _ => panic!("unexpected discovery request: {path}"),
        }
        },
        4,
    );
    let store = Store::memory();
    let discovery = probe(&store, &json!({"address": address, "apiKey": "fake"})).unwrap();
    assert_eq!(
        discovery,
        json!({
            "ok": true,
            "models": {
                "transcription": ["whisper-test"], "speech": ["test-tts"], "voices": ["test-voice"]
            }
        })
    );
    let failed = probe(&store, &json!({"address": address})).unwrap();
    assert_eq!(failed["field"], "apiKey");
    assert!(!failed.to_string().contains("untrusted server error"));
    server.join().unwrap();
}

#[test]
fn configured_speech_posts_text_and_converts_the_server_wav() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = exchange_fixture(
        listener,
        |headers, body| {
            assert!(headers.starts_with("POST /v1/audio/speech "));
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(
                body,
                json!({
                    "model": "test-tts", "input": "Text for testing", "voice": "test-voice", "response_format": "wav"
                })
            );
            let mut wav = b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0".to_vec();
            wav.extend_from_slice(&24_000_u32.to_le_bytes());
            wav.extend_from_slice(&96_000_u32.to_le_bytes());
            wav.extend_from_slice(b"\x04\0\x10\0data\x04\0\0\0");
            wav.extend_from_slice(&16_384_i16.to_le_bytes());
            wav.extend_from_slice(&0_i16.to_le_bytes());
            ("200 OK", wav)
        },
        1,
    );
    let store = Store::memory();
    save(&store, &configured(&address, None)).unwrap();
    let speech = speak(
        &store,
        &json!({"text": "Text for testing", "language": null}),
    )
    .unwrap();
    assert_eq!(speech["sampleRate"], 24_000);
    assert_eq!(js::bytes(&speech["pcm"]).unwrap(), 8192_i16.to_le_bytes());
    server.join().unwrap();
}

#[test]
fn configured_dictation_uploads_the_wav_with_the_selected_language() {
    use base64::{Engine, engine::general_purpose::STANDARD};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/v1", listener.local_addr().unwrap());
    let mut wav = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
    wav.extend_from_slice(&16_000_u32.to_le_bytes());
    wav.extend_from_slice(&32_000_u32.to_le_bytes());
    wav.extend_from_slice(b"\x02\0\x10\0data\x02\0\0\0\0\0");
    let encoded = STANDARD.encode(&wav);
    let server = exchange_fixture(
        listener,
        move |headers, body| {
            assert!(headers.starts_with("POST /v1/audio/transcriptions "));
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains("multipart/form-data; boundary=")
            );
            assert!(body.windows(wav.len()).any(|part| part == wav));
            let form = String::from_utf8_lossy(&body);
            assert!(form.contains("name=\"model\"\r\n\r\nwhisper-test\r\n"));
            assert!(form.contains("name=\"language\"\r\n\r\npt\r\n"));
            ("200 OK", br#"{"text":"  texto de teste  "}"#.to_vec())
        },
        1,
    );
    let store = Store::memory();
    save(&store, &configured(&address, None)).unwrap();
    let input = json!({"audio": {"__openrustBytes": encoded}});
    let result = transcribe(&store, &input, || Ok(json!({"language": "pt"}))).unwrap();
    assert_eq!(result["text"], "texto de teste");
    server.join().unwrap();
}
