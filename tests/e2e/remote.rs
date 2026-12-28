use std::collections::HashMap;
use std::io::BufRead as _;
use std::io::BufReader;
use std::io::Read as _;
use std::io::Write as _;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::Mutex;
use std::thread;

use crate::support::workspace;

pub type Objects = Arc<Mutex<HashMap<String, Vec<u8>>>>;

/// A minimal object store. It does not check signatures.
pub fn object_store() -> (String, Objects) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let objects = Objects::default();
    let shared = Arc::clone(&objects);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let target = request.split(' ').nth(1).unwrap_or_default();
            let path = target.split('?').next().unwrap().to_owned();
            let mut objects = shared.lock().unwrap();
            let (status, body) = if request.starts_with("PUT /read-only/") {
                ("403 Forbidden", Vec::new())
            } else if request.starts_with("PUT") {
                objects.insert(path, body);
                ("200 OK", Vec::new())
            } else {
                objects
                    .get(&path)
                    .map_or(("404 Not Found", Vec::new()), |data| {
                        ("200 OK", data.clone())
                    })
            };
            drop(objects);
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
        }
    });
    (url, objects)
}

/// How many task results are stored, without the records that explain misses.
pub fn results(objects: &Objects) -> usize {
    let objects = objects.lock().unwrap();
    objects
        .keys()
        .filter(|name| name.ends_with(".tar.zst"))
        .count()
}

#[test]
fn s3_shares_results_between_checkouts() {
    let (url, objects) = object_store();
    let mut env = vec![
        ("CACHEW_S3_BUCKET", "bucket"),
        ("CACHEW_S3_ENDPOINT", url.as_str()),
        ("AWS_ACCESS_KEY_ID", "id"),
        ("AWS_SECRET_ACCESS_KEY", "secret"),
    ];
    workspace()
        .cachew_env(&["run", "check"], &env)
        .assert_ok(&["3 ran"]);
    assert!(
        objects.lock().unwrap().is_empty(),
        "read-only unless enabled"
    );

    env.push(("CACHEW_S3_WRITE", "1"));
    workspace()
        .cachew_env(&["run", "check"], &env)
        .assert_ok(&["3 ran"]);
    assert_eq!(results(&objects), 3);

    // Another path and an empty local cache.
    workspace()
        .cachew_env(&["run", "check"], &env)
        .assert_ok(&["3 cached, 0 ran"]);

    for data in objects.lock().unwrap().values_mut() {
        data.truncate(20);
    }
    let broken = workspace().cachew_env(&["run", "check"], &env);
    broken.assert_ok(&["3 ran", "ignoring remote cache entry"]);
}

#[test]
fn included_files_count_for_shared_results() {
    let (url, _objects) = object_store();
    let env = [
        ("CACHEW_S3_BUCKET", "bucket"),
        ("CACHEW_S3_ENDPOINT", url.as_str()),
        ("CACHEW_S3_WRITE", "1"),
        ("AWS_ACCESS_KEY_ID", "id"),
        ("AWS_SECRET_ACCESS_KEY", "secret"),
    ];
    // Every checkout has an empty local cache and nothing built, so it cannot know the file.
    let checkout = |text: &str| {
        let workspace = workspace();
        workspace.write("shared.txt", text);
        let core = "pub fn one() -> i32 { include_str!(\"../../shared.txt\").len() as i32 }\n";
        workspace.write("core/src/lib.rs", core);
        workspace.cachew_env(&["run", "check"], &env)
    };
    checkout("1").assert_ok(&["3 ran"]);
    checkout("1").assert_ok(&["3 cached"]);
    checkout("2").assert_ok(&["1 cached, 2 ran"]);
    checkout("1").assert_ok(&["3 cached"]);
}

#[test]
fn an_unreachable_remote_does_not_fail_the_run() {
    let env = [
        ("CACHEW_S3_BUCKET", "bucket"),
        ("CACHEW_S3_ENDPOINT", "http://127.0.0.1:1"),
        ("AWS_ACCESS_KEY_ID", "id"),
        ("AWS_SECRET_ACCESS_KEY", "secret"),
    ];
    let output = workspace().cachew_env(&["run", "check"], &env);
    output.assert_ok(&["3 ran"]);
    assert_eq!(output.stderr.matches("continuing without it").count(), 1);
}

/// Needs an S3 server that checks signatures, with a bucket named `bucket`. CI starts one.
#[test]
fn a_real_s3_server_accepts_only_valid_keys() {
    let var = |name: &str| std::env::var(name).ok();
    let (Some(url), Some(id), Some(secret)) = (
        var("TEST_S3_ENDPOINT"),
        var("TEST_S3_ACCESS_KEY_ID"),
        var("TEST_S3_SECRET_ACCESS_KEY"),
    ) else {
        eprintln!("skipped: no S3 server given");
        return;
    };
    // A new prefix for each run, with characters that have to be escaped.
    let time = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    let prefix = format!("a b+ü/{time}");
    let config = format!(
        "[s3]\nbucket = \"bucket\"\nendpoint = \"{url}\"\nprefix = \"{prefix}\"\nwrite = true\n"
    );
    let keys = |secret: &str| {
        format!("[s3]\naccess-key-id = \"{id}\"\nsecret-access-key = \"{secret}\"\n")
    };
    let checkout = |secret: &str| {
        let workspace = workspace();
        workspace.write(".cachew.toml", &config);
        workspace.write(".cachew.local.toml", &keys(secret));
        workspace
    };
    let run = ["run", "build"];
    let wrong = checkout("wrong").cachew(&run);
    wrong.assert_ok(&["3 ran", "could not read from S3", "status 403"]);

    let first = checkout(&secret).cachew(&run);
    first.assert_ok(&["0 cached, 3 ran"]);
    assert!(!first.stderr.contains("warning"), "{}", first.stderr);

    // Another path and an empty local cache, so that the binary comes from the server.
    let second = checkout(&secret);
    second.cachew(&run).assert_ok(&["3 cached, 0 ran"]);
    let binary = format!("target/debug/app{}", std::env::consts::EXE_SUFFIX);
    let output = std::process::Command::new(second.path().join(binary))
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "app 1\n");
}

#[test]
fn refused_uploads_do_not_fail_the_run() {
    let (url, objects) = object_store();
    // The object store refuses everything in this bucket except for reading.
    let env = [
        ("CACHEW_S3_BUCKET", "read-only"),
        ("CACHEW_S3_ENDPOINT", url.as_str()),
        ("CACHEW_S3_WRITE", "1"),
        ("AWS_ACCESS_KEY_ID", "id"),
        ("AWS_SECRET_ACCESS_KEY", "secret"),
    ];
    let workspace = workspace();
    let output = workspace.cachew_env(&["run", "check"], &env);
    output.assert_ok(&["3 ran, 0 failed", "could not write to S3", "status 403"]);
    assert_eq!(output.stderr.matches("continuing without it").count(), 1);
    assert!(objects.lock().unwrap().is_empty(), "nothing was stored");
    workspace.cachew(&["run", "check"]).assert_ok(&["3 cached"]);
}
