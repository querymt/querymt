//! Resolve Hub revisions with a short deadline and preserve typed transport errors.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use hf_hub::api::sync::{ApiBuilder, ApiError};
use hf_hub::{Cache, Repo, RepoType};
use querymt::error::LLMError;
use vllm_cpp::{HuggingFaceError, HuggingFaceModel};

use crate::{context, error::load_error};

const CACHED_REVISION_TIMEOUT: Duration = Duration::from_secs(2);
const UNCACHED_REVISION_TIMEOUT: Duration = Duration::from_secs(60);
const WEIGHTS: &str = "model.safetensors";
const INDEX: &str = "model.safetensors.index.json";
const CONFIG: &str = "config.json";
const TOKENIZER: &str = "tokenizer.json";

pub(crate) fn resolve(
    repo: &str,
    revision: &str,
    file: Option<&str>,
    cache: Option<&Path>,
    offline: bool,
) -> Result<PathBuf, LLMError> {
    let endpoint = std::env::var("HF_ENDPOINT").ok().filter(|s| !s.is_empty());
    resolve_at(repo, revision, file, cache, offline, endpoint.as_deref())
}

fn resolve_at(
    repo: &str,
    revision: &str,
    file: Option<&str>,
    cache: Option<&Path>,
    offline: bool,
    endpoint: Option<&str>,
) -> Result<PathBuf, LLMError> {
    let model = match file {
        Some(file) => HuggingFaceModel::gguf(repo, file),
        None => HuggingFaceModel::safetensors(repo),
    }
    .revision(revision)
    .offline(true);
    let model = match cache {
        Some(root) => model.cache_dir(root),
        None => model,
    };
    // Keep the bindings' existing cache-only behavior and path validation.
    let from_bindings = model.resolve();
    let as_llm = |error| load_error(&vllm_cpp::Error::HuggingFace(error), offline);
    if offline || matches!(&from_bindings, Err(HuggingFaceError::InvalidInput { .. })) {
        return from_bindings.map_err(as_llm);
    }

    let cache = cache.map_or_else(Cache::from_env, |root| Cache::new(root.to_owned()));
    let target = Repo::with_revision(repo.to_owned(), RepoType::Model, revision.to_owned());
    let hub_error = |operation: &str, message: &dyn std::fmt::Display| {
        as_llm(HuggingFaceError::Hub {
            message: format!("{repo}@{revision}: {operation}: {message}"),
        })
    };
    let fallback = |operation: &str, error: ApiError| {
        if let ApiError::RequestError(source) = &error
            && transport_failure(source)
            && let Some(path) = complete_cache(cache.path(), repo, revision, file)
        {
            log::warn!(
                "vllm_cpp: Hugging Face Hub is unreachable; using the complete cached revision {repo}@{revision}: {error}"
            );
            return Ok(path);
        }
        Err(hub_error(operation, &error))
    };
    let mut builder = ApiBuilder::from_cache(cache.clone()).with_progress(false);
    if let Some(endpoint) = endpoint {
        builder = builder.with_endpoint(endpoint.trim_end_matches('/').to_owned());
    }
    if let Ok(token) = std::env::var("HF_TOKEN")
        && !token.trim().is_empty()
    {
        builder = builder.with_token(Some(token));
    }
    let api = builder
        .build()
        .map_err(|error| hub_error("build client", &error))?;
    let timeout = if complete_cache(cache.path(), repo, revision, file).is_some() {
        CACHED_REVISION_TIMEOUT
    } else {
        UNCACHED_REVISION_TIMEOUT
    };
    let result = api
        .repo(target.clone())
        .info_request()
        .config()
        .timeout_global(Some(timeout))
        .build()
        .call()
        .and_then(|mut response| response.body_mut().read_json::<hf_hub::api::RepoInfo>());
    let info = match result {
        Ok(info) => info,
        Err(error) => return fallback("resolve revision", ApiError::RequestError(Box::new(error))),
    };
    if !is_commit_hash(&info.sha)
        || (is_commit_hash(revision) && !revision.eq_ignore_ascii_case(&info.sha))
    {
        return Err(hub_error(
            "resolve revision",
            &"invalid commit returned by the Hub",
        ));
    }
    let pinned = Repo::with_revision(repo.to_owned(), RepoType::Model, info.sha.clone());
    let snapshot = cache.repo(pinned.clone()).pointer_path(&info.sha);
    let pinned = api.repo(pinned);
    let get = |name| {
        let local = snapshot.join(name);
        if nonempty_file(&local) {
            Ok(local)
        } else {
            pinned.download(name)
        }
    };
    let resolve_files = || -> Result<PathBuf, (&str, ApiError)> {
        let fetch = |name| get(name).map_err(|err| (name, err));
        if let Some(file) = file {
            return fetch(file);
        }
        fetch(CONFIG)?;
        fetch(TOKENIZER)?;
        for name in [
            "tokenizer_config.json",
            "generation_config.json",
            "chat_template.jinja",
        ] {
            if info.siblings.iter().any(|entry| entry.rfilename == name) {
                fetch(name)?;
            }
        }
        if info.siblings.iter().any(|entry| entry.rfilename == INDEX) {
            fetch(INDEX)?;
        }
        Ok(snapshot.clone())
    };
    let path = match resolve_files() {
        Ok(path) => path,
        Err((operation, error)) => return fallback(operation, error),
    };
    if file.is_none() {
        let indexed = info.siblings.iter().any(|entry| entry.rfilename == INDEX);
        let weights = if indexed {
            context::snapshot_shards(&path.join(INDEX)).map_err(|err| hub_error(INDEX, &err))?
        } else {
            std::collections::BTreeSet::from([WEIGHTS.to_owned()])
        };
        for name in &weights {
            if !info.siblings.iter().any(|entry| entry.rfilename == *name) {
                return Err(hub_error(name, &"missing from the Hub revision"));
            }
            if let Err(error) = get(name.as_str()) {
                return fallback(name, error);
            }
        }
    }
    if !is_commit_hash(revision) {
        cache
            .repo(target)
            .create_ref(&info.sha)
            .map_err(|err| hub_error("update cache ref", &err))?;
    }
    Ok(path)
}

fn nonempty_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

fn is_commit_hash(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn complete_cache(root: &Path, repo: &str, revision: &str, file: Option<&str>) -> Option<PathBuf> {
    // The bindings validate the revision and filename before we check for fallback.
    let target = Repo::with_revision(repo.to_owned(), RepoType::Model, revision.to_owned());
    let recorded;
    let commit = if is_commit_hash(revision) {
        revision
    } else {
        recorded =
            std::fs::read_to_string(root.join(target.folder_name()).join("refs").join(revision))
                .ok()?;
        let commit = recorded.trim();
        if !is_commit_hash(commit) {
            log::warn!(
                "ignoring refs/{revision} of {repo} in the Hugging Face cache: not a commit"
            );
            return None;
        }
        commit
    };
    let path = Cache::new(root.to_owned())
        .repo(target)
        .pointer_path(commit)
        .join(file.unwrap_or(CONFIG));
    if !nonempty_file(&path) {
        return None;
    }
    if file.is_some() {
        return Some(path);
    }
    let dir = path.parent()?;
    (nonempty_file(&dir.join(TOKENIZER)) && context::snapshot_bytes(dir).is_ok())
        .then(|| dir.to_owned())
}

fn transport_failure(error: &ureq::Error) -> bool {
    match error {
        ureq::Error::Timeout(_) | ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => true,
        ureq::Error::Io(error) => {
            matches!(
                error.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::NotConnected
                    | ErrorKind::TimedOut
                    | ErrorKind::NetworkUnreachable
                    | ErrorKind::HostUnreachable
                    | ErrorKind::NetworkDown
                    | ErrorKind::BrokenPipe
                    | ErrorKind::UnexpectedEof
            ) || {
                // ureq's resolver forwards std::net DNS failures as I/O errors.
                error
                    .to_string()
                    .starts_with("failed to lookup address information:")
                    || (cfg!(windows) && matches!(error.raw_os_error(), Some(11001..=11004)))
            }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Instant;

    const COMMIT: &str = "0123456789012345678901234567890123456789";

    fn fixture(cache: &Path) -> PathBuf {
        let repo = cache.join("models--owner--model");
        let snapshot = repo.join("snapshots").join(COMMIT);
        std::fs::create_dir_all(&snapshot).unwrap();
        std::fs::create_dir_all(repo.join("refs")).unwrap();
        std::fs::write(repo.join("refs/main"), COMMIT).unwrap();
        for file in [
            "config.json",
            "tokenizer.json",
            "model.safetensors",
            "test.gguf",
        ] {
            std::fs::write(snapshot.join(file), b"fixture").unwrap();
        }
        snapshot
    }

    fn endpoint(listener: &TcpListener) -> String {
        format!("http://{}", listener.local_addr().unwrap())
    }

    #[test]
    fn complete_requested_revision_is_used_on_connection_failure() {
        crate::tests::capture_logs();
        let cache = tempfile::tempdir().unwrap();
        let snapshot = fixture(cache.path());
        let unused = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = endpoint(&unused);
        drop(unused);
        for (revision, file) in [("main", None), (COMMIT, Some("test.gguf"))] {
            let path = resolve_at(
                "owner/model",
                revision,
                file,
                Some(cache.path()),
                false,
                Some(&endpoint),
            )
            .unwrap();
            assert_eq!(
                path,
                file.map_or_else(|| snapshot.clone(), |file| snapshot.join(file))
            );
        }
        assert!(crate::tests::logged(
            "WARN",
            "Hugging Face Hub is unreachable; using the complete cached revision owner/model@main"
        ));
        std::fs::remove_file(snapshot.join("model.safetensors")).unwrap();
        for revision in ["main", "another-branch"] {
            let error = resolve_at(
                "owner/model",
                revision,
                None,
                Some(cache.path()),
                false,
                Some(&endpoint),
            )
            .unwrap_err()
            .to_string();
            assert!(
                error.contains("resolve revision: request error:")
                    && error.contains("Connection refused"),
                "{error}"
            );
        }
    }

    #[test]
    fn hub_responses_do_not_use_the_cache() {
        let cache = tempfile::tempdir().unwrap();
        fixture(cache.path());
        for status in [401, 403, 404, 503] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let endpoint = endpoint(&listener);
            let server = thread::spawn(move || {
                let (mut client, _) = listener.accept().unwrap();
                let mut stream = BufReader::new(&client);
                loop {
                    let mut line = String::new();
                    if stream.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                write!(
                    client,
                    "HTTP/1.1 {status} Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            });
            let error = resolve_at(
                "owner/model",
                "main",
                Some("test.gguf"),
                Some(cache.path()),
                false,
                Some(&endpoint),
            )
            .unwrap_err()
            .to_string();
            server.join().unwrap();
            assert!(error.contains(&status.to_string()), "{error}");
        }
    }

    #[test]
    fn slow_revision_check_can_download_into_an_empty_cache() {
        let cache = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = endpoint(&listener);
        let server = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let stop = Instant::now() + Duration::from_secs(8);
            for i in 0..3 {
                let mut client = loop {
                    match listener.accept() {
                        Ok((client, _)) => break client,
                        Err(error) if error.kind() == ErrorKind::WouldBlock => {
                            if Instant::now() >= stop {
                                return;
                            }
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("fake Hub accept: {error}"),
                    }
                };
                client.set_nonblocking(false).unwrap();
                client
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&client);
                let mut request = String::new();
                while reader.read_line(&mut request).unwrap() > 0 && !request.ends_with("\r\n\r\n")
                {
                }
                if i == 0 {
                    assert!(request.starts_with("GET /api/models/owner/model"));
                    thread::sleep(Duration::from_secs(3));
                    let body =
                        format!(r#"{{"sha":"{COMMIT}","siblings":[{{"rfilename":"test.gguf"}}]}}"#);
                    let _ = write!(
                        client,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                } else {
                    assert!(
                        request
                            .starts_with(&format!("GET /owner/model/resolve/{COMMIT}/test.gguf "))
                    );
                    let (end, body) = if i == 1 { (0, "g") } else { (3, "gguf") };
                    write!(client, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{end}/4\r\nETag: test-blob\r\nX-Repo-Commit: {COMMIT}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                }
            }
        });
        let started = Instant::now();
        let result = resolve_at(
            "owner/model",
            "main",
            Some("test.gguf"),
            Some(cache.path()),
            false,
            Some(&endpoint),
        );
        let elapsed = started.elapsed();
        println!("empty cache: {elapsed:.3?}");
        server.join().unwrap();
        assert_eq!(std::fs::read(result.unwrap()).unwrap(), b"gguf");
        assert!(elapsed >= Duration::from_secs(3), "{elapsed:?}");
    }

    #[test]
    fn stalled_revision_check_uses_cache_within_the_timeout() {
        let cache = tempfile::tempdir().unwrap();
        let snapshot = fixture(cache.path());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = endpoint(&listener);
        let (done, stop) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let (_client, _) = listener.accept().unwrap();
            let _ = stop.recv_timeout(Duration::from_secs(3));
        });
        let started = Instant::now();
        let result = resolve_at(
            "owner/model",
            "main",
            None,
            Some(cache.path()),
            false,
            Some(&endpoint),
        );
        let elapsed = started.elapsed();
        let _ = done.send(());
        server.join().unwrap();
        println!("complete cache: {elapsed:.3?}");
        assert_eq!(result.unwrap(), snapshot);
        assert!(
            (CACHED_REVISION_TIMEOUT..Duration::from_secs(3)).contains(&elapsed),
            "{elapsed:?}"
        );
    }
}
