//! The pinned local Whisper Medium model: status, verification and explicit
//! download against a local plain-HTTP server. No test downloads the real
//! ~0.8 GB file and no test touches the owner's HOME.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use warp_scribe_core::paths::Paths;
use warp_scribe_core::whisper::model::clear_verify_cache;
use warp_scribe_core::whisper::{
    DownloadError, MAX_MODEL_THREADS, MODEL_FILE, MODEL_ID, MODEL_SHA256, MODEL_SIZE, MODEL_URL,
    ModelPin, ModelState, WhisperModel, download_model, model_state_with_pin, pinned_model,
    thread_budget, verify_model,
};

const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn make_pin(url: String, size: u64, sha256: &str) -> ModelPin {
    ModelPin {
        url,
        file_name: "tiny-model.bin".to_string(),
        size,
        sha256: sha256.to_string(),
    }
}

async fn serve_once(
    status_line: &'static str,
    body: &'static [u8],
    declared_len: Option<u64>,
) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    let handle = tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        counter.fetch_add(1, Ordering::SeqCst);
        let mut request = [0u8; 2048];
        let _ = stream.read(&mut request).await;
        let length = declared_len.unwrap_or(body.len() as u64);
        let header = format!(
            "HTTP/1.1 {status_line}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
        );
        let _ = stream.write_all(header.as_bytes()).await;
        let _ = stream.write_all(body).await;
        let _ = stream.flush().await;
    });
    (format!("http://{addr}/model.bin"), hits, handle)
}

#[test]
fn production_pins_cover_the_selectable_models() {
    let pin = pinned_model();
    assert_eq!(MODEL_ID, "whisper-medium");
    assert_eq!(MODEL_FILE, "ggml-medium-q8_0.bin");
    assert_eq!(
        MODEL_URL,
        "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-medium-q8_0.bin"
    );
    assert_eq!(MODEL_SIZE, 823_369_779);
    assert_eq!(MODEL_SHA256.len(), 64);
    assert!(MODEL_SHA256.chars().all(|ch| ch.is_ascii_hexdigit()));
    assert_eq!(pin.file_name, MODEL_FILE);
    assert_eq!(pin.size, MODEL_SIZE);
    assert_eq!(pin.sha256, MODEL_SHA256);
    assert_eq!(WhisperModel::ALL.len(), 4);
    let mut files = std::collections::BTreeSet::new();
    let mut ids = std::collections::BTreeSet::new();
    for model in WhisperModel::ALL {
        let pin = model.pin();
        assert_eq!(pin.url, model.url());
        assert_eq!(pin.file_name, model.file_name());
        assert_eq!(pin.size, model.size());
        assert_eq!(pin.sha256, model.sha256());
        assert!(pin.file_name.ends_with(".bin"));
        assert!(
            pin.url
                .starts_with("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/")
        );
        assert_eq!(pin.sha256.len(), 64);
        assert!(pin.sha256.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert!(files.insert(pin.file_name.clone()));
        assert!(ids.insert(model.model_id()));
        assert!(warp_scribe_core::whisper::is_local_model_id(
            model.model_id()
        ));
    }
    let budget = thread_budget();
    assert!((1..=MAX_MODEL_THREADS).contains(&budget));
}

#[test]
fn paths_place_models_under_the_private_scribe_tree() {
    let paths = Paths::for_home("/scratch/home");
    assert_eq!(
        paths.models_dir,
        std::path::PathBuf::from("/scratch/home/.warp/scribe/models")
    );
}

#[test]
fn model_state_reports_missing_partial_invalid_and_ready() {
    let dir = tempfile::tempdir().unwrap();
    let pin = make_pin("http://127.0.0.1/unused".to_string(), 3, ABC_SHA256);
    assert_eq!(model_state_with_pin(dir.path(), &pin), ModelState::Missing);

    let part = dir.path().join("tiny-model.bin.part");
    std::fs::write(&part, b"ab").unwrap();
    assert_eq!(
        model_state_with_pin(dir.path(), &pin),
        ModelState::Downloading {
            downloaded: 2,
            total: 3
        }
    );
    // A partial larger than the pin is corrupt, not progress.
    std::fs::write(&part, b"abcd").unwrap();
    assert!(matches!(
        model_state_with_pin(dir.path(), &pin),
        ModelState::Invalid { .. }
    ));
    std::fs::remove_file(&part).unwrap();

    let final_path = dir.path().join("tiny-model.bin");
    std::fs::write(&final_path, b"ab").unwrap();
    assert!(matches!(
        model_state_with_pin(dir.path(), &pin),
        ModelState::Invalid { .. }
    ));
    std::fs::write(&final_path, b"abd").unwrap();
    assert!(matches!(
        model_state_with_pin(dir.path(), &pin),
        ModelState::Invalid { .. }
    ));

    // Re-downloading over an invalid final shows the partial progress rather
    // than hiding it behind the old Invalid state.
    std::fs::write(&part, b"ab").unwrap();
    assert_eq!(
        model_state_with_pin(dir.path(), &pin),
        ModelState::Downloading {
            downloaded: 2,
            total: 3
        }
    );
    std::fs::remove_file(&part).unwrap();

    std::fs::write(&final_path, b"abc").unwrap();
    clear_verify_cache();
    assert_eq!(
        model_state_with_pin(dir.path(), &pin),
        ModelState::Ready {
            path: final_path.clone(),
            size: 3
        }
    );
    assert_eq!(verify_model(dir.path(), &pin).unwrap(), final_path);
}

#[tokio::test]
async fn explicit_download_verifies_renames_and_is_private() {
    let (url, hits, server) = serve_once("200 OK", b"abc", None).await;
    let dir = tempfile::tempdir().unwrap();
    let pin = make_pin(url, 3, ABC_SHA256);

    let path = download_model(dir.path(), &pin).await.unwrap();
    server.await.unwrap();
    assert_eq!(path, dir.path().join("tiny-model.bin"));
    assert_eq!(std::fs::read(&path).unwrap(), b"abc");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(!dir.path().join("tiny-model.bin.part").exists());
    #[cfg(unix)]
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // A verified file is returned without another request (the server is gone).
    let again = download_model(dir.path(), &pin).await.unwrap();
    assert_eq!(again, path);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn download_rejects_a_bad_checksum_and_removes_the_partial() {
    let (url, _hits, server) = serve_once("200 OK", b"abd", None).await;
    let dir = tempfile::tempdir().unwrap();
    let pin = make_pin(url, 3, ABC_SHA256);

    let error = download_model(dir.path(), &pin).await.unwrap_err();
    server.await.unwrap();
    assert_eq!(error, DownloadError::Checksum);
    let message = error.to_string();
    assert!(message.contains("checksum"), "{message}");
    assert!(matches!(
        model_state_with_pin(dir.path(), &pin),
        ModelState::Missing
    ));
    assert!(!dir.path().join("tiny-model.bin.part").exists());
}

#[tokio::test]
async fn download_rejects_a_declared_length_mismatch_and_http_errors() {
    let (url, _hits, server) = serve_once("200 OK", b"abcd", Some(4)).await;
    let dir = tempfile::tempdir().unwrap();
    let pin = make_pin(url, 3, ABC_SHA256);
    let error = download_model(dir.path(), &pin).await.unwrap_err();
    server.await.unwrap();
    assert_eq!(
        error,
        DownloadError::Length {
            expected: 3,
            actual: 4
        }
    );
    assert!(matches!(
        model_state_with_pin(dir.path(), &pin),
        ModelState::Missing
    ));

    let (url, _hits, server) = serve_once("404 Not Found", b"nope", None).await;
    let pin = make_pin(url, 3, ABC_SHA256);
    let error = download_model(dir.path(), &pin).await.unwrap_err();
    server.await.unwrap();
    assert_eq!(error, DownloadError::Status(404));
    assert!(error.to_string().contains("404"));
    assert!(matches!(
        model_state_with_pin(dir.path(), &pin),
        ModelState::Missing
    ));
}

#[tokio::test]
async fn download_replaces_an_invalid_existing_file_only_after_verification() {
    let (url, _hits, server) = serve_once("200 OK", b"abc", None).await;
    let dir = tempfile::tempdir().unwrap();
    let pin = make_pin(url, 3, ABC_SHA256);
    let final_path = dir.path().join("tiny-model.bin");
    std::fs::write(&final_path, b"old").unwrap();
    clear_verify_cache();

    let path = download_model(dir.path(), &pin).await.unwrap();
    server.await.unwrap();
    assert_eq!(path, final_path);
    assert_eq!(std::fs::read(&final_path).unwrap(), b"abc");
    assert!(matches!(
        model_state_with_pin(dir.path(), &pin),
        ModelState::Ready { .. }
    ));
}
