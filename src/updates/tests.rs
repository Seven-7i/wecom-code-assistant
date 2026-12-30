use super::*;
use std::{fs, time::Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

#[test]
fn compares_release_versions_by_semantic_precedence() -> Result<()> {
    assert_eq!(newer("0.2.9", "v0.2.10")?, Some(Version::new(0, 2, 10)));
    for tag in ["0.1.9", "v0.2.0+build.9", "v0.3.0-beta.1"] {
        assert_eq!(newer("0.2.0", tag)?, None);
    }
    assert!(newer("0.2.0", "latest").is_err());
    Ok(())
}

async fn serve(body: Vec<u8>) -> Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/package", listener.local_addr()?);
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut reader = tokio::io::BufReader::new(&mut stream);
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" { break; }
        }
        let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
        stream.write_all(header.as_bytes()).await.unwrap();
        stream.write_all(&body).await.unwrap();
    });
    Ok(url)
}

fn metadata(bytes: &[u8]) -> Asset {
    Asset {
        name: ASSET_NAME.into(), size: bytes.len() as u64, state: "uploaded".into(),
        digest: Some(format!("sha256:{:x}", Sha256::digest(bytes))),
    }
}

#[tokio::test]
async fn rejects_incomplete_or_corrupt_download_before_handoff() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let target = dir.path().join("old.exe");
    fs::write(&target, b"old")?;
    let client = reqwest::Client::builder().no_proxy().build()?;
    for bad in [b"bad".as_slice(), b"ab"] {
        let result = download(&client, &serve(bad.into()).await?, &metadata(b"abc"),
            &Version::new(1, 0, 0), &target, std::process::id(), |_| {}).await;
        assert!(result.is_err());
        assert_eq!(fs::read(&target)?, b"old");
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    }
    Ok(())
}

// Exercise real Windows image locks, replacement and restart without opening a tray,
// touching user settings or starting a second bot.
#[tokio::test]
async fn replaces_locked_exe_and_rolls_back_when_new_process_exits() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("助手 user's & updates");
    fs::create_dir(&dir)?;
    let source = dir.join("Fixture.cs");
    let exe = dir.join("fixture.exe");
    fs::write(&source, r#"
using System;
using System.IO;
using System.Reflection;
using System.Threading;
[assembly: AssemblyInformationalVersion("9.8.7")]
class Fixture {
    static void Main(string[] args) {
        if (args.Length == 1 && args[0] == "--fixture-parent") { Console.ReadLine(); return; }
        string dir = AppDomain.CurrentDomain.BaseDirectory;
        string ready = Environment.GetEnvironmentVariable("WCA_UPDATE_READY");
        if (!String.IsNullOrEmpty(ready)) {
            if (File.Exists(Path.Combine(dir, "fail-new"))) Environment.Exit(42);
            using (var e = EventWaitHandle.OpenExisting(ready)) e.Set();
        }
        File.WriteAllText(Path.Combine(dir, "restarted"), String.Join(" ", args) + "|" +
            Environment.GetEnvironmentVariable("WCA_UPDATE_FAILURE"));
    }
}"#)?;
    let csc = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join(r"Microsoft.NET\Framework64\v4.0.30319\csc.exe");
    let compiler = Command::new(csc).args(["/nologo", "/target:exe"])
        .arg(format!("/out:{}", exe.display())).arg(source).output()?;
    ensure!(compiler.status.success(), "{}", String::from_utf8_lossy(&compiler.stdout));
    let payload = fs::read(exe)?;
    let target = dir.join("企微助手.exe");
    let client = reqwest::Client::builder().no_proxy().build()?;
    for rollback in [false, true] {
        let mut original = payload.clone();
        original.extend_from_slice(b"OLD");
        fs::write(&target, &original)?;
        if rollback { fs::write(dir.join("fail-new"), b"")?; }
        let mut parent = Command::new(&target).arg("--fixture-parent")
            .stdin(Stdio::piped()).creation_flags(0x0800_0000).spawn()?;
        let prepared = download(&client, &serve(payload.clone()).await?, &metadata(&payload),
            &Version::new(9, 8, 7), &target, parent.id(), |_| {}).await?;
        let stage = prepared.dir.path().to_owned();
        prepared.install(true)?;
        assert_eq!(fs::read(&target)?, original);
        drop(parent.stdin.take());
        parent.wait()?;
        let marker = dir.join("restarted");
        let until = Instant::now() + Duration::from_secs(20);
        while !marker.exists() || stage.exists() {
            ensure!(Instant::now() < until, "update handoff did not complete (rollback={rollback})");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let result = fs::read_to_string(&marker)?;
        assert!(result.starts_with("--resume-service|"));
        assert_eq!(result != "--resume-service|", rollback);
        assert_eq!(fs::read(&target)?, if rollback { &original } else { &payload }.as_slice());
        fs::remove_file(marker)?;
    }
    Ok(())
}
