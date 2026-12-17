//! Exercise real CLI, snapshot, RPC, lease, namespace and socket paths. Only SSH's
//! network hop is replaced: each target gets a private hostname and queue on disk.
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_superlab");

struct Service(Child);
impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn write(path: &Path, value: Value) {
    fs::write(path, value.to_string()).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn output(cmd: &mut Command) -> Value {
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{cmd:?}: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn distribute() {
    // Run as a non-root uid even in root-run CI. Mappings affect this child only.
    if std::env::var_os("FORGE_TEST_NS").is_none() {
        assert!(
            Command::new("unshare")
                .args(["--user", "--map-user=1000", "--map-group=1000", "--keep-caps"])
                .arg(std::env::current_exe().unwrap())
                .env("FORGE_TEST_NS", "1")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let root = std::env::temp_dir().join(format!("fp-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("web/js")).unwrap();
    fs::create_dir(repo.join("src")).unwrap();
    fs::write(repo.join("src/web.rs"), "assets![\n\"index.html\" => HTML,\n\"js/app.js\" => JS,\n];").unwrap();
    fs::write(repo.join("web/index.html"), "<script src=\"js/app.js\"></script>").unwrap();
    fs::write(repo.join("web/js/app.js"), "console.log('ok')").unwrap();
    for args in [["init", "-q"], ["add", "."]] {
        assert!(Command::new("git").current_dir(&repo).args(args).status().unwrap().success());
    }
    let ssh = root.join("ssh");
    fs::write(
        &ssh,
        r#"#!/bin/sh
set -eu
while test "$1" != --; do shift; done
shift
exec unshare --user --map-current-user --uts --keep-caps sh -ec '
  hostname "$1"
  shift
  if test -f ./rpc-down && test "$6" = rpc; then exit 255; fi
  if test -f ./lose-receipt && test "$6" = receive; then
    "$@" >/dev/null
    exit 255
  fi
  exec "$@"
' sh "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
    let config = |who: &str, recipes: &[&str]| {
        let commands: Vec<_> = recipes
            .iter()
            .map(|&name| {
                json!({
                    "name":name,"argv":match name {
                        "validate"=>vec!["/usr/bin/test","-f","web/index.html"],
                        _=>vec!["/bin/false"],
                    },"mem_bytes":128<<20,"cpu_secs":2,"timeout_ms":2000,"max_file_bytes":1<<20
                })
            })
            .collect();
        json!({"config":{
            "data_dir":root.join(who),"workspace_root":root.join(who).join("ws"),
            "repos":[{"name":"superlab","recipes":recipes}],"recipes":commands,
            "lease_ms":3000,"min_free_disk_bytes":1,"min_free_ram_bytes":1,"max_snapshot_bytes":1<<20,"max_output_bytes":512
        },"max_work_jobs":1})
    };
    let member = |host: &str| {
        let file = root.join(format!("{host}.json"));
        let mut worker = config(host, &["validate", "test"]);
        worker["serve_rpc"] = true.into();
        worker["config"]["local_role"] = "worker".into();
        worker["config"]["trusted_worker"] = host.into();
        write(&file, json!({"forge":worker}));
        json!({"id":host,"trusted_worker":host,"legacy":host=="alpha","max_active":1,
            "offload":{"ssh_host":host,"remote_argv":[BIN,"ops","--ops-config",file,"jobs","receive"]},
            "rpc_argv":[BIN,"ops","--ops-config",file,"jobs","rpc"]})
    };
    let alpha = member("alpha");
    let beta = member("beta");
    let socket = root.join("s");
    let qa = root.join("static.json");
    write(&qa, json!({"forge":config("static",&["validate-web"])}));
    let service = Service(
        Command::new(BIN)
            .args(["ops", "--ops-config"])
            .arg(&qa)
            .args(["jobs", "static-serve", "--socket"])
            .arg(&socket)
            .spawn()
            .unwrap(),
    );
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(socket.exists());
    let static_worker = json!({"id":"static","static_socket":socket,"static_uid":1000,"max_active":1});
    let mut hub = config("hub", &["validate", "test", "validate-web"]);
    hub["repo_dirs"] = json!({"superlab":repo});
    let file = root.join("hub.json");
    let cli = |args: &[&str]| {
        let mut cmd = Command::new(BIN);
        cmd.current_dir(&root)
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .args(["ops", "--ops-config"])
            .arg(&file)
            .arg("jobs")
            .args(args);
        cmd
    };
    let work = |host: &str| {
        output(Command::new(&ssh).current_dir(&root).args([
            "--",
            host,
            BIN,
            "ops",
            "--ops-config",
            &format!("{host}.json"),
            "jobs",
            "work",
        ]))
    };
    // Legacy hub talking to the upgraded worker.
    hub["offload"] = alpha["offload"].clone();
    hub["rpc_argv"] = alpha["rpc_argv"].clone();
    write(&file, json!({"forge":hub}));
    let single = ["submit", "--repo", "superlab", "--recipe", "validate", "--key", "legacy"];
    assert_eq!(output(&mut cli(&single))["job"]["id"], 1);
    assert_eq!(work("alpha")["state"], "succeeded");
    hub.as_object_mut().unwrap().remove("offload");
    hub.as_object_mut().unwrap().remove("rpc_argv");
    hub["workers"] = json!([alpha, beta, static_worker]);
    hub["batch_recipes"] = json!(["validate", "test", "validate-web"]);
    write(&file, json!({"forge":hub}));
    assert_eq!(output(&mut cli(&["status", "1"]))["worker"], "alpha");
    let retry = output(&mut cli(&single));
    assert_eq!(retry["duplicate"], true);
    assert_eq!(retry["job"]["id"], 1);
    let batch = ["batch", "--repo", "superlab", "--recipe", "validate,test", "--key", "pair"];
    let first = output(&mut cli(&batch));
    let id = first["id"].to_string();
    let a = &first["parts"][0];
    let b = &first["parts"][1];
    assert_ne!(a["worker"], b["worker"]);
    assert_eq!(a["snapshot"], b["snapshot"]);
    assert_eq!(first["state"], "queued");
    assert_eq!(output(&mut cli(&batch))["duplicate"], true);
    assert!(
        !cli(&["submit", "--repo", "superlab", "--recipe", "validate", "--key", "busy"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(work(a["worker"].as_str().unwrap())["state"], "succeeded");
    assert_eq!(work(b["worker"].as_str().unwrap())["state"], "failed");
    assert_eq!(output(&mut cli(&["batch-status", &id]))["state"], "partial");
    let list = cli(&["list"]).output().unwrap();
    assert_eq!(String::from_utf8(list.stdout).unwrap().lines().count(), 3);
    hub["workers"] = json!([alpha, static_worker]);
    write(&file, json!({"forge":hub}));
    let validate = ["batch", "--repo", "superlab", "--recipe", "validate,validate-web", "--key", "web"];
    let sealed = output(&mut cli(&validate));
    assert_eq!(sealed["parts"][1]["worker"], "static");
    assert_eq!(sealed["parts"][1]["state"], "succeeded");
    assert!(sealed["parts"][1]["started_ms"].is_i64());
    assert_eq!(work("alpha")["snapshot"], sealed["snapshot"]);
    assert_eq!(output(&mut cli(&["batch-status", &sealed["id"].to_string()]))["state"], "succeeded");

    // Recreate a crash after both reservations, before either worker got the request.
    // Use new worker keys so neither key has a receipt. Stale reservations stop
    // consuming capacity, and retrying this submission must never dispatch again.
    let db = rusqlite::Connection::open(root.join("hub/forge-routes.db")).unwrap();
    let run = sealed["id"].as_i64().unwrap();
    let orphan = |age: i64| {
        for part in sealed["parts"].as_array().unwrap() {
            let mut job: superlab::forge::JobStatus = serde_json::from_value(part.clone()).unwrap();
            job.created_ms -= age;
            job.updated_ms = job.created_ms;
            job.state = superlab::forge::JobState::Queued;
            job.dispatch_error = Some("delivery unconfirmed".into());
            job.attempts = 0;
            job.exit_code = None;
            assert_eq!(
                db.execute(
                    "UPDATE routes SET worker_key='missing-'||id,active=1,pending=1,data=?1 WHERE id=?2",
                    rusqlite::params![serde_json::to_string(&job).unwrap(), job.id],
                )
                .unwrap(),
                1
            );
        }
    };
    orphan(0);
    let fresh = output(&mut cli(&validate));
    assert_eq!(fresh["state"], "unknown");
    assert_eq!(fresh["parts"][1]["state"], "queued");
    orphan(600_000);
    fs::write(root.join("rpc-down"), "").unwrap();
    let partial = cli(&["list"]).output().unwrap();
    assert!(partial.status.success());
    assert!(String::from_utf8(partial.stderr).unwrap().contains("legacy Forge history unavailable"));
    assert!(String::from_utf8(partial.stdout).unwrap().contains(&run.to_string()));
    let unavailable = output(&mut cli(&validate));
    assert_eq!(unavailable["parts"][0]["state"], "queued", "failed RPC cannot prove missing delivery");
    assert_eq!(unavailable["parts"][1]["state"], "unknown");
    fs::remove_file(root.join("rpc-down")).unwrap();
    let expired = output(&mut cli(&validate));
    assert_eq!(expired["duplicate"], true);
    assert_eq!(expired["parts"][0]["state"], "unknown");
    assert_eq!(expired["parts"][1]["state"], "unknown");
    assert_eq!(
        db.query_row("SELECT sum(active+pending) FROM routes WHERE run=?1", [run], |r| r.get::<_, i64>(0)).unwrap(),
        0
    );
    assert_eq!(output(&mut cli(&validate)), expired);
    drop(db);
    fs::write(repo.join("web/js/app.js"), "import x from './missing.js';").unwrap();
    assert!(!cli(&validate).output().unwrap().status.success());
    assert_eq!(output(&mut cli(&["batch-status", &run.to_string()]))["state"], "unknown");
    let web = ["submit", "--repo", "superlab", "--recipe", "validate-web", "--key", "broken"];
    assert_eq!(output(&mut cli(&web))["job"]["state"], "failed");
    drop(service);
    let lost = ["submit", "--repo", "superlab", "--recipe", "validate", "--key", "lost", "--worker", "alpha"];
    fs::write(root.join("lose-receipt"), "").unwrap();
    let result = output(&mut cli(&lost));
    assert_eq!(result["job"]["dispatch_error"], "delivery unconfirmed");
    assert_eq!(output(&mut cli(&lost))["duplicate"], true);
    assert_eq!(output(&mut cli(&["cancel", &result["job"]["id"].to_string()]))["state"], "cancelled");
    assert!(
        !cli(&["batch", "--repo", "superlab", "--recipe", "validate,validate-web", "--key", "offline"])
            .output()
            .unwrap()
            .status
            .success()
    );
    fs::remove_dir_all(root).unwrap();
}
