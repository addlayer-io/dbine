use super::*;

fn cfg(opts: &[(&str, &str)]) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "postgres".into(),
        host: "127.0.0.1".into(),
        port: 5432,
        ..Default::default()
    };
    for (k, v) in opts {
        c.options.insert((*k).into(), (*v).into());
    }
    c
}

#[test]
fn loopback_hosts_use_the_nodes_own_port() {
    for h in [
        "",
        " ",
        "localhost",
        "LOCALHOST",
        "127.0.0.1",
        "127.1.2.3",
        "::1",
        "[::1]",
    ] {
        assert!(is_loopback(h), "{h}");
        assert_eq!(ssm_document(h), SSM_LOCAL_DOC, "{h}");
    }
    for h in [
        "db.internal",
        "10.0.0.5",
        "mydb.abc.us-east-1.rds.amazonaws.com",
        "::2",
    ] {
        assert!(!is_loopback(h), "{h}");
        assert_eq!(ssm_document(h), SSM_REMOTE_DOC, "{h}");
    }
}

#[test]
fn ssm_spec_and_arguments() {
    let c = cfg(&[("ssm.enabled", "true"), ("ssm.target", " i-0abc123 ")]);
    let s = Spec::of(&c, "localhost", 5432).unwrap().unwrap();
    assert_eq!(s.document(), Some(SSM_LOCAL_DOC));
    assert_eq!(s.tool(), Tool::Aws);
    let a = s.args(40001);
    assert_eq!(
        a[..6],
        [
            "ssm",
            "start-session",
            "--target",
            "i-0abc123",
            "--document-name",
            SSM_LOCAL_DOC
        ]
    );
    assert_eq!(a[6], "--parameters");
    let p: serde_json::Value = serde_json::from_str(&a[7]).unwrap();
    assert_eq!(
        p,
        serde_json::json!({"portNumber": ["5432"], "localPortNumber": ["40001"]})
    );
    assert_eq!(a.len(), 8);
    // No profile or region: the child inherits the user's.
    assert!(s.envs().is_empty());

    let c = cfg(&[
        ("ssm.enabled", "true"),
        ("ssm.target", "i-0abc123"),
        ("ssm.profile", "prod-admin"),
        ("ssm.region", "eu-west-1"),
    ]);
    let s = Spec::of(&c, "mydb.cluster-x.eu-west-1.rds.amazonaws.com", 3306)
        .unwrap()
        .unwrap();
    assert_eq!(s.document(), Some(SSM_REMOTE_DOC));
    let a = s.args(40002);
    assert_eq!(a[5], SSM_REMOTE_DOC);
    let p: serde_json::Value = serde_json::from_str(&a[7]).unwrap();
    assert_eq!(
        p,
        serde_json::json!({
            "host": ["mydb.cluster-x.eu-west-1.rds.amazonaws.com"],
            "portNumber": ["3306"],
            "localPortNumber": ["40002"],
        })
    );
    // The profile and region go in the environment, never as arguments.
    assert!(!a.iter().any(|x| x == "prod-admin"
        || x == "eu-west-1"
        || x.starts_with("--profile")
        || x.starts_with("--region")));
    assert_eq!(
        s.envs(),
        vec![
            ("AWS_PROFILE", "prod-admin".to_string()),
            ("AWS_REGION", "eu-west-1".to_string()),
            ("AWS_DEFAULT_REGION", "eu-west-1".to_string()),
        ]
    );
}

#[test]
fn ssm_settings_are_checked() {
    let err = |opts: &[(&str, &str)], host: &str| {
        Spec::of(&cfg(opts), host, 5432).unwrap_err().to_string()
    };
    assert!(err(&[("ssm.enabled", "true")], "").contains("falta el nodo"));
    assert!(
        err(&[("ssm.enabled", "true"), ("ssm.target", "--debug")], "").contains("no es válido")
    );
    assert!(
        err(&[("ssm.enabled", "true"), ("ssm.target", "i-1 i-2")], "").contains("no es válido")
    );
    assert!(err(
        &[
            ("ssm.enabled", "true"),
            ("ssm.target", "i-1"),
            ("ssm.region", "eu west")
        ],
        ""
    )
    .contains("región"));
    assert!(err(&[("ssm.enabled", "true"), ("ssm.target", "i-1")], "-oops").contains("servidor"));
    // Off: nothing.
    assert_eq!(
        Spec::of(&cfg(&[("ssm.target", "i-1")]), "", 5432).unwrap(),
        None
    );
}

#[test]
fn k8s_spec_and_arguments() {
    let c = cfg(&[("k8s.enabled", "true"), ("k8s.name", "pg")]);
    let s = Spec::of(&c, "127.0.0.1", 5432).unwrap().unwrap();
    // A service by default, on the connection's port, in the current context.
    assert_eq!(
        s.args(40003),
        [
            "port-forward",
            "--address=127.0.0.1",
            "service/pg",
            "40003:5432"
        ]
    );
    assert_eq!(s.document(), None);
    assert!(s.envs().is_empty());

    let c = cfg(&[
        ("k8s.enabled", "true"),
        ("k8s.context", "arn:aws:eks:us-east-1:1234:cluster/prod"),
        ("k8s.namespace", "data"),
        ("k8s.kind", "pod"),
        ("k8s.name", "mysql-0"),
        ("k8s.port", "3306"),
    ]);
    let s = Spec::of(&c, "anything", 13306).unwrap().unwrap();
    assert_eq!(
        s.args(40004),
        [
            "port-forward",
            "--context=arn:aws:eks:us-east-1:1234:cluster/prod",
            "--namespace=data",
            "--address=127.0.0.1",
            "pod/mysql-0",
            "40004:3306",
        ]
    );
    let c = cfg(&[
        ("k8s.enabled", "true"),
        ("k8s.kind", "deployment"),
        ("k8s.name", "db"),
    ]);
    assert!(Spec::of(&c, "", 1).unwrap().unwrap().args(1)[2].starts_with("deployment/db"));
}

#[test]
fn k8s_settings_are_checked() {
    let err =
        |opts: &[(&str, &str)], port: u16| Spec::of(&cfg(opts), "", port).unwrap_err().to_string();
    assert!(err(&[("k8s.enabled", "true")], 5432).contains("falta el nombre"));
    assert!(
        err(&[("k8s.enabled", "true"), ("k8s.name", "Bad_Name")], 5432).contains("no es válido")
    );
    assert!(err(
        &[
            ("k8s.enabled", "true"),
            ("k8s.name", "pg"),
            ("k8s.kind", "job")
        ],
        5432
    )
    .contains("tipo"));
    assert!(err(
        &[
            ("k8s.enabled", "true"),
            ("k8s.name", "pg"),
            ("k8s.namespace", "-n")
        ],
        5432
    )
    .contains("namespace"));
    assert!(err(
        &[
            ("k8s.enabled", "true"),
            ("k8s.name", "pg"),
            ("k8s.context", "--kubeconfig=/x")
        ],
        5432
    )
    .contains("contexto"));
    assert!(err(
        &[
            ("k8s.enabled", "true"),
            ("k8s.name", "pg"),
            ("k8s.port", "abc")
        ],
        5432
    )
    .contains("puerto"));
    // No port anywhere.
    assert!(err(&[("k8s.enabled", "true"), ("k8s.name", "pg")], 0).contains("puerto remoto"));
}

#[test]
fn readiness_is_read_from_the_tools_output() {
    assert!(ready_line(
        Tool::Aws,
        "Port 40100 opened for sessionId user-0a1b2c.",
        40100
    ));
    assert!(ready_line(Tool::Aws, "Waiting for connections...", 40100));
    assert!(!ready_line(
        Tool::Aws,
        "Port 40101 opened for sessionId user-0a1b2c.",
        40100
    ));
    assert!(!ready_line(
        Tool::Aws,
        "Starting session with SessionId: user-0a1b2c",
        40100
    ));
    assert!(ready_line(
        Tool::Kubectl,
        "Forwarding from 127.0.0.1:40100 -> 5432",
        40100
    ));
    assert!(!ready_line(
        Tool::Kubectl,
        "Forwarding from [::1]:40100 -> 5432",
        40100
    ));
    assert!(!ready_line(
        Tool::Kubectl,
        "Forwarding from 127.0.0.1:401000 -> 5432",
        40100
    ));
    assert!(!ready_line(
        Tool::Kubectl,
        "Handling connection for 40100",
        40100
    ));
    assert!(broken_line(
        Tool::Kubectl,
        "E1222 portforward.go:413] lost connection to pod"
    ));
    assert!(!broken_line(Tool::Kubectl, "Handling connection for 40100"));
}

#[test]
fn a_free_port_can_be_bound() {
    let p = free_port().unwrap();
    assert_ne!(p, 0);
    std::net::TcpListener::bind(("127.0.0.1", p)).unwrap();
    assert!(port_taken(
        "Unable to listen on port 40100: Listeners failed to create"
    ));
    assert!(port_taken("bind: Address already in use"));
    assert!(!port_taken("TargetNotConnected"));
}

#[test]
fn the_child_finds_the_plugin_beside_the_tool() {
    let current = std::env::join_paths(["/a/bin", "/b/bin"]).unwrap();
    let found = vec![
        PathBuf::from("/opt/aws/bin/aws"),
        PathBuf::from("/a/bin/kubectl"),
    ];
    let p = child_path(Some(&current), &found);
    let dirs: Vec<PathBuf> = std::env::split_paths(&p).collect();
    // DBine's own PATH first, as it was.
    assert_eq!(dirs[0], PathBuf::from("/a/bin"));
    assert_eq!(dirs[1], PathBuf::from("/b/bin"));
    assert!(dirs.contains(&PathBuf::from("/opt/aws/bin")));
    // Not twice.
    assert_eq!(
        dirs.iter()
            .filter(|d| d.as_path() == Path::new("/a/bin"))
            .count(),
        1
    );
}

#[test]
fn failures_are_explained() {
    let e = explain(
        Tool::Aws,
        "An error occurred (TargetNotConnected) when calling the StartSession operation: i-1 is not connected.",
    );
    assert!(
        e.starts_with("el nodo administrado no está conectado"),
        "{e}"
    );
    assert!(e.contains("Lo que dijo aws: An error occurred"), "{e}");
    let e = explain(Tool::Aws, "An error occurred (AccessDeniedException) when calling the StartSession operation: User: arn:aws:iam::1:user/x is not authorized to perform: ssm:StartSession");
    assert!(e.contains("ssm:StartSession"), "{e}");
    assert!(explain(
        Tool::Aws,
        "Unable to locate credentials. You can configure credentials by running \"aws configure\"."
    )
    .starts_with("no hay credenciales"));
    assert!(explain(
        Tool::Aws,
        "SessionManagerPlugin is not found. Please refer to SessionManager Documentation here"
    )
    .starts_with(MISSING_PLUGIN));
    assert!(
        explain(Tool::Kubectl, "error: context \"nope\" does not exist")
            .starts_with("ese contexto no existe")
    );
    assert!(explain(
        Tool::Kubectl,
        "Error from server (NotFound): services \"pg\" not found"
    )
    .starts_with("el destino no existe"));
    assert!(explain(
        Tool::Kubectl,
        "Error from server (Forbidden): pods \"pg-0\" is forbidden"
    )
    .contains("permiso"));
    assert_eq!(
        explain(Tool::Kubectl, ""),
        "«kubectl» terminó sin abrir el puerto"
    );
    assert_eq!(
        explain(Tool::Kubectl, "weird"),
        "«kubectl» terminó sin abrir el puerto: weird"
    );
}

#[test]
fn kubectl_listings_lose_their_kind() {
    assert_eq!(
        names(vec![
            "service/pg".into(),
            "service/mysql".into(),
            "pg".into()
        ]),
        ["mysql", "pg"]
    );
    assert_eq!(
        scope("prod", Some("data")).unwrap(),
        [
            "--context=prod",
            "--namespace=data",
            "--request-timeout=15s"
        ]
    );
    assert_eq!(scope("", Some("")).unwrap(), ["--request-timeout=15s"]);
    assert!(scope("-x", None).is_err());
    assert!(scope("ok", Some("Bad")).is_err());
}

// ------------------------------------------------------------- lifecycle

#[cfg(unix)]
mod lifecycle {
    use super::*;

    fn running(pid: u32) -> bool {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { kill(pid as i32, 0) == 0 }
    }

    async fn gone(pid: u32) -> bool {
        for _ in 0..200 {
            if !running(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        false
    }

    async fn start(
        script: &str,
        tool: Tool,
        local: u16,
        limit: Duration,
    ) -> Result<Forward, Failed> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        Forward::start(
            Path::new("/bin/sh"),
            &["-c".into(), script.into()],
            &[],
            &path,
            tool,
            local,
            limit,
            None,
        )
        .await
    }

    #[tokio::test]
    async fn ready_then_stopped_when_dropped() {
        let f = start(
            "echo 'Port 40200 opened for sessionId s-1.'; sleep 300",
            Tool::Aws,
            40200,
            Duration::from_secs(10),
        )
        .await
        .unwrap();
        assert!(f.is_alive());
        assert_eq!(f.local_port(), 40200);
        assert!(f.output().contains("opened for sessionId"));
        let pid = f.pid();
        assert!(running(pid));
        drop(f);
        assert!(gone(pid).await, "the forward's process outlived it");
    }

    #[tokio::test]
    async fn the_whole_group_goes() {
        let dir = std::env::temp_dir().join(format!("dbine-fwd-group-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("grandchild");
        let script = format!(
            "sleep 300 & echo $! > '{}'; echo 'Forwarding from 127.0.0.1:40201 -> 5432'; wait",
            file.display()
        );
        let f = start(&script, Tool::Kubectl, 40201, Duration::from_secs(10))
            .await
            .unwrap();
        let mut grandchild = 0u32;
        for _ in 0..100 {
            if let Ok(s) = std::fs::read_to_string(&file) {
                if let Ok(p) = s.trim().parse() {
                    grandchild = p;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(grandchild > 0 && running(grandchild));
        f.stop(Duration::from_secs(1));
        assert!(gone(grandchild).await, "what the tool started outlived it");
        drop(f);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn an_exit_before_the_port_opens_says_why() {
        let r = start(
            "echo 'Error from server (NotFound): services \"pg\" not found' >&2; exit 1",
            Tool::Kubectl,
            40202,
            Duration::from_secs(10),
        )
        .await;
        match r {
            Err(Failed::Exited(said)) => {
                assert!(said.contains("NotFound"), "{said}");
                assert!(explain(Tool::Kubectl, &said).starts_with("el destino no existe"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn no_ready_line_in_time_is_a_timeout_and_the_process_goes() {
        let dir = std::env::temp_dir().join(format!("dbine-fwd-timeout-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pid");
        let script = format!(
            "echo $$ > '{}'; echo 'Starting session'; sleep 300",
            file.display()
        );
        let r = start(&script, Tool::Aws, 40203, Duration::from_millis(600)).await;
        match r {
            Err(Failed::Timeout(said)) => assert!(said.contains("Starting session"), "{said}"),
            other => panic!("{other:?}"),
        }
        let pid: u32 = std::fs::read_to_string(&file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(gone(pid).await, "a forward that timed out kept running");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_crash_after_ready_marks_it_dead() {
        let f = start(
            "echo 'Forwarding from 127.0.0.1:40204 -> 5432'; sleep 0.3; echo 'boom' >&2; exit 3",
            Tool::Kubectl,
            40204,
            Duration::from_secs(10),
        )
        .await
        .unwrap();
        assert!(f.is_alive());
        for _ in 0..200 {
            if !f.is_alive() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(!f.is_alive(), "an ended forward still looks alive");
        assert!(f.output().contains("boom"));
    }

    #[tokio::test]
    async fn a_lost_pod_marks_it_broken_while_it_runs() {
        let f = start(
            "echo 'Forwarding from 127.0.0.1:40205 -> 5432'; sleep 0.2; echo 'E1222 portforward.go:413] lost connection to pod' >&2; sleep 300",
            Tool::Kubectl,
            40205,
            Duration::from_secs(10),
        )
        .await
        .unwrap();
        let pid = f.pid();
        for _ in 0..200 {
            if !f.is_alive() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(!f.is_alive());
        // Still running: closing it stops it.
        assert!(running(pid));
        drop(f);
        assert!(gone(pid).await);
    }
}

// ----------------------------------------------- fake tools, real databases

/// The forwards end to end, with fake `aws` and `kubectl` on `PATH` (Python
/// scripts that forward the local port to a dbine-test-* container like the
/// real tools do) and real queries through them on PostgreSQL and MySQL:
/// `DBINE_TEST_FAKE_FORWARD=1 cargo test -p dbine forwards -- --ignored`.
#[cfg(unix)]
#[tokio::test]
#[ignore]
async fn live_fake_tools_carry_real_queries() {
    use crate::tunnels::{Open, Tunnels};
    use std::os::unix::fs::PermissionsExt;
    if std::env::var("DBINE_TEST_FAKE_FORWARD").is_err() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("dbine-fake-forward-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("calls.log");
    let write = |name: &str, body: &str| {
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/usr/bin/env python3\n{FORWARDER}\n{body}")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    write("aws", FAKE_AWS);
    write("kubectl", FAKE_KUBECTL);
    write("session-manager-plugin", "sys.exit(0)\n");
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![dir.clone()];
    paths.extend(std::env::split_paths(&old_path));
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    std::env::set_var("DBINE_FAKE_LOG", &log);
    std::env::set_var(
        "DBINE_FAKE_HOSTS",
        "pg.internal=127.0.0.1,my.internal=127.0.0.1",
    );

    let result = async {
        assert_eq!(
            installed(),
            Installed {
                aws: true,
                ssm_plugin: true,
                kubectl: true,
                sandboxed: false
            }
        );
        let (contexts, current) = kube_contexts().await.unwrap();
        assert_eq!(contexts, ["dev", "prod"]);
        assert_eq!(current.as_deref(), Some("dev"));
        assert_eq!(kube_namespaces("dev").await.unwrap(), ["data", "default"]);
        assert_eq!(
            kube_targets("dev", "data", "service").await.unwrap(),
            ["mysql", "pg"]
        );

        let engines = [
            ("postgres", "postgres", "pw", 25010u16, "pg.internal", "pg"),
            ("mysql", "root", "pw", 25011u16, "my.internal", "mysql"),
        ];
        let tunnels = Tunnels::default();
        for (driver, user, pass, port, remote_name, svc) in engines {
            let base = || ConnectionConfig {
                driver: driver.into(),
                host: "127.0.0.1".into(),
                port,
                username: Some(user.into()),
                password: Some(pass.into()),
                ..Default::default()
            };
            let ways: Vec<(&str, ConnectionConfig)> = vec![
                ("ssm-node", {
                    let mut c = base();
                    c.options.insert("ssm.enabled".into(), "true".into());
                    c.options.insert("ssm.target".into(), "i-0fake".into());
                    c.options
                        .insert("ssm.profile".into(), "fake-profile".into());
                    c.options.insert("ssm.region".into(), "eu-west-1".into());
                    c
                }),
                ("ssm-remote", {
                    let mut c = base();
                    c.host = remote_name.into();
                    c.options.insert("ssm.enabled".into(), "true".into());
                    c.options.insert("ssm.target".into(), "i-0fake".into());
                    c
                }),
                ("k8s", {
                    let mut c = base();
                    c.host = String::new();
                    c.port = 0;
                    c.options.insert("k8s.enabled".into(), "true".into());
                    c.options.insert("k8s.context".into(), "dev".into());
                    c.options.insert("k8s.namespace".into(), "data".into());
                    c.options.insert("k8s.kind".into(), "service".into());
                    c.options.insert("k8s.name".into(), svc.into());
                    c.options.insert("k8s.port".into(), port.to_string());
                    c
                }),
            ];
            for (way, saved) in ways {
                let id = format!("fake-{driver}-{way}");
                let query = |saved: ConnectionConfig| {
                    let tunnels = &tunnels;
                    let id = id.clone();
                    async move {
                        let mut cfg = saved;
                        let open = tunnels.route(Some(&id), &mut cfg).await.unwrap().unwrap();
                        assert_eq!(cfg.host, "127.0.0.1");
                        assert_eq!(cfg.port, open.local_port());
                        assert!(cfg
                            .options
                            .keys()
                            .all(|k| !k.starts_with("ssm.") && !k.starts_with("k8s.")));
                        let mut s = dbine_drivers::open_session(&cfg, None)
                            .await
                            .unwrap_or_else(|e| panic!("{id}: {e}"));
                        let mut out = dbine_driver::QueryOutcome::default();
                        s.execute("SELECT 4242", 10, &mut out).await.unwrap();
                        assert!(out.error.is_none(), "{id}: {:?}", out.error);
                        assert!(
                            format!("{:?}", out.results).contains("4242"),
                            "{id}: {:?}",
                            out.results
                        );
                        drop(s);
                        open
                    }
                };
                let first = tunnels
                    .route(Some(&id), &mut saved.clone())
                    .await
                    .unwrap()
                    .unwrap();
                let Open::Forward(f) = &first else {
                    panic!("{id}: not a forward")
                };
                let pid = f.pid();
                // A query through it; the next session reuses the same forward.
                let again = query(saved.clone()).await;
                assert_eq!(again.local_port(), first.local_port(), "{id}: reopened");
                drop(again);

                // The process dies: the next session sees it and opens another.
                signal_group(pid, SIGKILL);
                for _ in 0..200 {
                    if !first.is_alive() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                assert!(!first.is_alive(), "{id}: a killed forward looks alive");
                tunnels.recheck(&id).await;
                drop(first);
                let second = query(saved.clone()).await;
                let Open::Forward(f2) = &second else { panic!() };
                let pid2 = f2.pid();
                assert_ne!(pid2, pid, "{id}: not reopened");
                drop(second);

                // Disconnecting stops its process.
                tunnels.close(&id);
                let mut stopped = false;
                for _ in 0..200 {
                    if !lifecycle_running(pid2) {
                        stopped = true;
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                assert!(stopped, "{id}: the forward outlived the connection");
            }
        }

        // What the fake tools got: the right document, the profile and region
        // in the environment and never on the command line.
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(
            calls.contains(SSM_LOCAL_DOC) && calls.contains(SSM_REMOTE_DOC),
            "{calls}"
        );
        assert!(
            calls.contains("\"AWS_PROFILE\": \"fake-profile\""),
            "{calls}"
        );
        assert!(calls.contains("\"AWS_REGION\": \"eu-west-1\""), "{calls}");
        assert!(
            calls.contains("--context=dev") && calls.contains("service/pg"),
            "{calls}"
        );

        // A node that isn't connected: the message says so.
        let mut c = cfg(&[("ssm.enabled", "true"), ("ssm.target", "i-offline")]);
        c.port = 25010;
        let e = Tunnels::default()
            .route(None, &mut c)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            e.starts_with("el nodo administrado no está conectado"),
            "{e}"
        );
        // Two ways at once: refused.
        let mut c = cfg(&[
            ("ssm.enabled", "true"),
            ("ssm.target", "i-1"),
            ("k8s.enabled", "true"),
        ]);
        assert!(Tunnels::default().route(None, &mut c).await.is_err());
    }
    .await;

    std::env::set_var("PATH", old_path);
    std::env::remove_var("DBINE_FAKE_LOG");
    std::env::remove_var("DBINE_FAKE_HOSTS");
    std::fs::remove_dir_all(&dir).unwrap();
    result
}

#[cfg(unix)]
fn lifecycle_running(pid: u32) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { kill(pid as i32, 0) == 0 }
}

/// What both fake tools share: forward 127.0.0.1:`local` to `host:port`,
/// like the real ones, after printing their ready line.
#[cfg(unix)]
const FORWARDER: &str = r#"
import json, os, socket, sys, threading

def log(entry):
    with open(os.environ["DBINE_FAKE_LOG"], "a") as f:
        f.write(json.dumps(entry) + "\n")

def pump(a, b):
    try:
        while True:
            d = a.recv(65536)
            if not d:
                break
            b.sendall(d)
    except OSError:
        pass
    finally:
        for s in (a, b):
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

def serve(local, host, port, ready):
    srv = socket.socket()
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", local))
    srv.listen(16)
    print(ready, flush=True)
    while True:
        c, _ = srv.accept()
        u = socket.create_connection((host, port))
        threading.Thread(target=pump, args=(c, u), daemon=True).start()
        threading.Thread(target=pump, args=(u, c), daemon=True).start()
"#;

#[cfg(unix)]
const FAKE_AWS: &str = r#"
args = sys.argv[1:]
log({"tool": "aws", "args": args, "env": {k: os.environ.get(k) for k in ("AWS_PROFILE", "AWS_REGION")}})
assert args[:2] == ["ssm", "start-session"], args
target = args[args.index("--target") + 1]
doc = args[args.index("--document-name") + 1]
params = json.loads(args[args.index("--parameters") + 1])
if target == "i-offline":
    print("An error occurred (TargetNotConnected) when calling the StartSession operation: i-offline is not connected.", file=sys.stderr, flush=True)
    sys.exit(254)
local = int(params["localPortNumber"][0])
port = int(params["portNumber"][0])
if doc == "AWS-StartPortForwardingSessionToRemoteHost":
    hosts = dict(h.split("=") for h in os.environ["DBINE_FAKE_HOSTS"].split(","))
    host = hosts[params["host"][0]]
else:
    assert doc == "AWS-StartPortForwardingSession", doc
    assert "host" not in params, params
    host = "127.0.0.1"
print("Starting session with SessionId: fake-1", flush=True)
serve(local, host, port, "Port %d opened for sessionId fake-1.\nWaiting for connections..." % local)
"#;

#[cfg(unix)]
const FAKE_KUBECTL: &str = r#"
args = sys.argv[1:]
log({"tool": "kubectl", "args": args})
if args[:2] == ["config", "get-contexts"]:
    print("dev\nprod")
    sys.exit(0)
if args[:2] == ["config", "current-context"]:
    print("dev")
    sys.exit(0)
if args[:2] == ["get", "namespaces"]:
    print("namespace/default\nnamespace/data")
    sys.exit(0)
if args[:2] == ["get", "services"]:
    print("service/pg\nservice/mysql")
    sys.exit(0)
assert args[0] == "port-forward", args
assert "--address=127.0.0.1" in args, args
target = [a for a in args[1:] if not a.startswith("--")][0]
local, remote = [a for a in args[1:] if not a.startswith("--")][1].split(":")
if target.endswith("/missing"):
    print('Error from server (NotFound): services "missing" not found', file=sys.stderr, flush=True)
    sys.exit(1)
serve(int(local), "127.0.0.1", int(remote), "Forwarding from 127.0.0.1:%s -> %s\nForwarding from [::1]:%s -> %s" % (local, remote, local, remote))
"#;

// ------------------------------------------------- leftovers of a crash

mod leftovers {
    use super::super::registry::{self, command_matches, same_unix, same_windows, Entry, Proc};
    use super::*;

    fn entry(program: &str, args: &[&str], started: &str, pgid: i64) -> Entry {
        Entry {
            owner_pid: 1,
            owner_started: "never".into(),
            pid: 4242,
            pgid,
            started: started.into(),
            program: program.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
        }
    }

    #[test]
    fn the_command_line_must_be_the_recorded_one() {
        let args: Vec<String> = ["ssm", "start-session", "--target", "i-1"]
            .iter()
            .map(|a| a.to_string())
            .collect();
        let aws = "/usr/local/bin/aws";
        assert!(command_matches(
            "/usr/local/bin/aws ssm start-session --target i-1",
            aws,
            &args
        ));
        assert!(command_matches(
            "aws ssm start-session --target i-1",
            aws,
            &args
        ));
        // An interpreter running the tool.
        assert!(command_matches(
            "/opt/homebrew/bin/python3 /usr/local/bin/aws ssm start-session --target i-1",
            aws,
            &args
        ));
        // Another target, another program, something else on that PID.
        assert!(!command_matches(
            "/usr/local/bin/aws ssm start-session --target i-2",
            aws,
            &args
        ));
        assert!(!command_matches(
            "/usr/bin/vim ssm start-session --target i-1",
            aws,
            &args
        ));
        assert!(!command_matches("/bin/sleep 300", aws, &args));
        assert!(!command_matches("", aws, &args));
        assert!(!command_matches("/usr/local/bin/aws", aws, &[]));
    }

    #[test]
    fn start_time_and_group_must_match_too() {
        let e = entry(
            "/usr/local/bin/kubectl",
            &["port-forward", "svc/pg", "1:2"],
            "Tue Dec 22 10:00:00 2026",
            4242,
        );
        let now = |started: &str, pgid: i64| Proc {
            started: started.into(),
            command: "/usr/local/bin/kubectl port-forward svc/pg 1:2".into(),
            pgid,
        };
        assert!(same_unix(&e, &now("Tue Dec 22 10:00:00 2026", 4242)));
        assert!(!same_unix(&e, &now("Tue Dec 22 10:00:01 2026", 4242)));
        assert!(!same_unix(&e, &now("Tue Dec 22 10:00:00 2026", 77)));
        let mut blank = e.clone();
        blank.started.clear();
        assert!(!same_unix(&blank, &now("", 4242)));
        // Windows: the image path (any case) and the creation time.
        let w = entry(
            r"C:\Program Files\Amazon\AWSCLIV2\aws.exe",
            &["ssm"],
            "2026-12-22T10:00:00.0000000Z",
            0,
        );
        let wnow = |started: &str, image: &str| Proc {
            started: started.into(),
            command: image.into(),
            pgid: 0,
        };
        assert!(same_windows(
            &w,
            &wnow(
                "2026-12-22T10:00:00.0000000Z",
                r"c:\program files\amazon\awscliv2\AWS.EXE"
            )
        ));
        assert!(!same_windows(
            &w,
            &wnow("2026-12-22T10:00:00.0000000Z", r"C:\Windows\notepad.exe")
        ));
        assert!(!same_windows(
            &w,
            &wnow(
                "2026-12-22T11:00:00.0000000Z",
                r"C:\Program Files\Amazon\AWSCLIV2\aws.exe"
            )
        ));
    }

    #[cfg(unix)]
    mod processes {
        use super::*;
        use std::process::{Child, Command};

        fn sleep_program() -> &'static str {
            ["/bin/sleep", "/usr/bin/sleep"]
                .into_iter()
                .find(|p| Path::new(p).is_file())
                .unwrap()
        }

        /// A stand-in for a forward's tool: its own process group, like
        /// the real ones.
        fn spawn(args: &[&str]) -> Child {
            use std::os::unix::process::CommandExt;
            Command::new(sleep_program())
                .args(args)
                .process_group(0)
                .spawn()
                .unwrap()
        }

        /// A PID that no longer runs.
        fn dead_pid() -> u32 {
            let mut c = Command::new("/usr/bin/true").spawn().unwrap();
            let pid = c.id();
            c.wait().unwrap();
            pid
        }

        fn dir(name: &str) -> PathBuf {
            let d =
                std::env::temp_dir().join(format!("dbine-fwd-reg-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        /// The entry a crashed DBine (a PID that's gone) left for `child`.
        fn leftover(dir: &Path, child: &Child, args: &[&str], started: Option<&str>) -> PathBuf {
            let now = registry::proc_info(child.id()).unwrap();
            let e = Entry {
                owner_pid: dead_pid(),
                owner_started: "Mon Jan  1 00:00:00 2001".into(),
                pid: child.id(),
                pgid: now.pgid,
                started: started.map(String::from).unwrap_or(now.started),
                program: sleep_program().into(),
                args: args.iter().map(|a| a.to_string()).collect(),
            };
            let f = dir.join(format!("{}-{}.json", e.owner_pid, e.pid));
            std::fs::write(&f, serde_json::to_vec(&e).unwrap()).unwrap();
            f
        }

        fn ended_within(child: &mut Child, limit: Duration) -> bool {
            let until = std::time::Instant::now() + limit;
            while std::time::Instant::now() < until {
                if child.try_wait().unwrap().is_some() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            false
        }

        /// The start time doesn't depend on the clock or the time zone: one
        /// that moved made DBine take a running owner for a crashed one.
        #[test]
        fn a_start_time_outlives_a_clock_change() {
            let mut child = spawn(&["300"]);
            let started = registry::proc_info(child.id()).unwrap().started;
            child.kill().unwrap();
            child.wait().unwrap();
            if cfg!(target_os = "linux") {
                let (boot, ticks) = started.split_once(':').unwrap();
                assert_eq!(boot.len(), 36, "{started}");
                assert!(ticks.parse::<u64>().unwrap() > 0, "{started}");
            } else {
                let at = chrono::NaiveDateTime::parse_from_str(&started, "%a %b %e %H:%M:%S %Y")
                    .unwrap();
                let off = (chrono::Utc::now().naive_utc() - at).num_seconds().abs();
                assert!(off < 60, "not in UTC: {started}");
            }
        }

        #[test]
        fn the_start_is_read_past_any_program_name() {
            let stat = "42 (a) b (c) S 1 42 42 0 -1 4194304 1 2 3 4 5 6 7 8 20 0 1 0 987654 9 10";
            assert_eq!(registry::start_ticks(stat), Some(987654));
            assert_eq!(registry::start_ticks("42 (sleep) S 1"), None);
            assert_eq!(registry::start_ticks(""), None);
        }

        #[test]
        fn a_live_leftover_is_stopped() {
            let d = dir("live");
            let mut child = spawn(&["301"]);
            let f = leftover(&d, &child, &["301"], None);
            let stopped = registry::sweep(&d);
            assert_eq!(stopped, vec![child.id()]);
            assert!(
                ended_within(&mut child, Duration::from_secs(5)),
                "the leftover kept running"
            );
            assert!(!f.exists());
            std::fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn a_reused_pid_is_left_alone() {
            let d = dir("reused");
            let mut child = spawn(&["302"]);
            // Same PID, another command: the forward ended and the PID went
            // to something else.
            let f = leftover(&d, &child, &["999"], None);
            // Same PID and command, another start time.
            let d2 = dir("reused-time");
            let f2 = leftover(&d2, &child, &["302"], Some("Mon Jan  1 00:00:00 2001"));
            assert!(registry::sweep(&d).is_empty());
            assert!(registry::sweep(&d2).is_empty());
            assert!(
                child.try_wait().unwrap().is_none(),
                "a process that isn't the forward was stopped"
            );
            assert!(!f.exists() && !f2.exists(), "the entries stay");
            child.kill().unwrap();
            child.wait().unwrap();
            std::fs::remove_dir_all(&d).unwrap();
            std::fs::remove_dir_all(&d2).unwrap();
        }

        #[test]
        fn stale_entries_are_cleared_and_a_running_dbines_kept() {
            let d = dir("stale");
            // Its process is gone.
            let gone = Entry {
                owner_pid: dead_pid(),
                owner_started: "x".into(),
                pid: dead_pid(),
                pgid: 0,
                started: "y".into(),
                program: "/usr/local/bin/aws".into(),
                args: vec!["ssm".into()],
            };
            let f1 = d.join("1-1.json");
            std::fs::write(&f1, serde_json::to_vec(&gone).unwrap()).unwrap();
            let f2 = d.join("2-2.json");
            std::fs::write(&f2, b"not json").unwrap();
            let f3 = d.join(".3-3.tmp");
            std::fs::write(&f3, b"{").unwrap();
            // One of this (running) DBine: kept, its process untouched.
            let mut mine = spawn(&["303"]);
            let f4 = registry::record(&d, mine.id(), sleep_program(), &["303".into()]).unwrap();
            assert!(registry::sweep(&d).is_empty());
            assert!(!f1.exists() && !f2.exists() && !f3.exists());
            assert!(f4.exists());
            assert!(mine.try_wait().unwrap().is_none());
            mine.kill().unwrap();
            mine.wait().unwrap();
            std::fs::remove_dir_all(&d).unwrap();
        }

        #[tokio::test]
        async fn a_forward_is_on_record_while_it_runs() {
            let d = dir("record");
            let path = std::env::var_os("PATH").unwrap_or_default();
            let f = Forward::start(
                Path::new("/bin/sh"),
                &[
                    "-c".into(),
                    "echo 'Forwarding from 127.0.0.1:40206 -> 5432'; sleep 300".into(),
                ],
                &[],
                &path,
                Tool::Kubectl,
                40206,
                Duration::from_secs(10),
                Some(&d),
            )
            .await
            .unwrap();
            let files: Vec<_> = std::fs::read_dir(&d)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .collect();
            assert_eq!(files.len(), 1, "{files:?}");
            let e: Entry = serde_json::from_slice(&std::fs::read(&files[0]).unwrap()).unwrap();
            assert_eq!((e.pid, e.pgid), (f.pid(), f.pid() as i64));
            assert_eq!(e.program, "/bin/sh");
            assert_eq!(e.owner_pid, std::process::id());
            drop(f);
            for _ in 0..200 {
                if !files[0].exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(!files[0].exists(), "the entry outlived the forward");
            std::fs::remove_dir_all(&d).unwrap();
        }
    }
}
