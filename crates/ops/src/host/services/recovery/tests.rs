use super::*;

fn names(slot: Slot, listing: &str) -> Result<BTreeMap<String, String>, HostError> {
    Ok(instances(slot, listing)?
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect())
}

#[test]
fn compose_must_show_the_expected_journal_and_no_running_producers() {
    for (slot, other) in [(Slot::A, Slot::B), (Slot::B, Slot::A)] {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let c = "c".repeat(64);
        let db = format!("{} running {a}", journal(slot));
        let expected = names(slot, &db).unwrap();
        assert_eq!(
            expected,
            names(slot, &format!("{db}\nalloy running {b}\n")).unwrap()
        );
        assert_ne!(
            expected,
            names(slot, &format!("{} running {b}", journal(slot))).unwrap()
        );
        for bad in [
            String::new(),
            db.replace("running", "paused"),
            format!("{db}\nworker exited {a}"),
            format!("{db}\nworker exited {b}\nworker exited {c}"),
            format!("{db}\nworker exited abc"),
            format!("{db} extra"),
            format!("{db}\n{} running {b}", journal(slot)),
        ] {
            assert!(names(slot, &bad).is_err());
        }
        for name in APPLICATIONS.map(str::to_owned).into_iter().chain([
            guard(slot),
            guard(other),
            journal(other),
        ]) {
            let exited = format!("{name} exited {b}");
            let pinned = names(slot, &format!("{db}\n{exited}")).unwrap();
            assert_eq!(pinned, names(slot, &format!("{exited}\n{db}")).unwrap());
            assert_ne!(
                pinned,
                names(slot, &format!("{db}\n{name} exited {c}")).unwrap()
            );
            for state in [
                "running",
                "restarting",
                "paused",
                "created",
                "dead",
                "unknown",
            ] {
                assert!(names(slot, &format!("{db}\n{name} {state} {b}")).is_err());
            }
        }
    }
}

fn data() -> (String, String, String) {
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    (
        format!("journal-pg-a running {a}\nworker exited {b}\n"),
        format!(
            "{a} metrilark journal-pg-a running 2026-12-19T04:31:16.033Z 0001-01-01T00:00:00Z unless-stopped true false false false 153 0"
        ),
        format!(
            "{b} metrilark worker exited 2026-12-19T04:31:16.123456789Z 2026-12-19T04:31:18Z no false false false false 0 0"
        ),
    )
}

#[test]
fn matching_container_ids_and_restart_counters_do_not_hide_a_restart() {
    let (listing, db, worker) = data();
    let selected = instances(Slot::A, &listing).unwrap();
    let check = |rows: &str| verify(Slot::A, &selected, rows).unwrap();
    let expected = check(&format!("{db}\n{worker}\n"));
    assert_eq!(expected, check(&format!("{worker}\n{db}")));
    for other in [
        worker.replace("123456789", "123456790"),
        worker.replace(":18Z", ":19Z"),
        worker.replace("0 0", "0 1"),
    ] {
        assert_ne!(expected, check(&format!("{db}\n{other}")));
    }
    assert_ne!(
        expected,
        check(&format!("{}\n{worker}", db.replace("153", "194")))
    );
}

#[test]
fn every_inspection_must_match_the_project_state_and_known_container() {
    let (listing, db, worker) = data();
    let selected = instances(Slot::A, &listing).unwrap();
    let fails = |rows: &str| assert_eq!(verify(Slot::A, &selected, rows), Err(INVALID));
    fails(&db);
    fails(&worker);
    fails(&format!("{db}\n{worker}\n{worker}"));
    fails(&format!("{db}\n{worker}\nextra"));
    for (from, to) in [
        (" metrilark ", " elsewhere "),
        (" worker ", " api "),
        (" exited ", " running "),
        ("bbbb", "cccc"),
        (" no ", " unless-stopped "),
        (" no ", " always "),
        (" no ", " on-failure "),
        (" no ", "  "),
        (":18Z", ":12Z"),
        ("123456789Z", "1234567890Z"),
        (":18Z", ":18"),
        ("2026-", "0001-"),
        ("false", "true"),
        ("0 0", "1 0"),
        ("0 0", "0 -1"),
    ] {
        fails(&format!("{db}\n{}", worker.replace(from, to)));
    }
    for (from, to) in [
        (" true ", " false "),
        ("153", "0"),
        ("unless-stopped", "always"),
        ("running", "paused"),
        ("0001-", "2027-"),
    ] {
        fails(&format!("{}\n{worker}", db.replace(from, to)));
    }
}

#[test]
fn local_inspection_has_fixed_environment_and_bounded_output() {
    let command = local("/usr/bin/docker");
    let keys = command
        .get_envs()
        .map(|(key, _)| key.to_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        keys,
        ["COMPOSE_PROJECT_NAME", "DOCKER_HOST", "HOME", "PATH"]
    );
    let compose = Compose::of("/bin/sh", std::time::Duration::from_secs(5));
    let run = |cap| {
        compose.capture(
            Command::new("/bin/sh").args(["-c", "printf 12345"]),
            Some(cap),
        )
    };
    assert_eq!(run(5).unwrap(), "12345");
    assert!(run(4).is_err());
}

#[test]
#[ignore = "requires a local Docker socket and cached postgres:18.6-bookworm"]
fn observe_disposable_instances() {
    let output = Command::new("python3")
        .args(["-I", "scripts/dev/restore_instances_live.py", INSPECT])
        .args(LIST)
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .output()
        .expect("container fixture");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let [paused, first, repeated, restarted, automatic]: [[String; 2]; 5] =
        serde_json::from_slice(&output.stdout).expect("five snapshots");
    let evaluate =
        |[listing, details]: &[String; 2]| verify(Slot::A, &instances(Slot::A, listing)?, details);
    assert_eq!(evaluate(&paused), Err(INVALID));
    let original = evaluate(&first).unwrap();
    assert_eq!(evaluate(&repeated), Ok(original));
    assert_eq!(
        instances(Slot::A, &first[0]),
        instances(Slot::A, &restarted[0])
    );
    assert_ne!(original, evaluate(&restarted).unwrap());
    assert!(instances(Slot::A, &automatic[0]).is_ok());
    assert_eq!(evaluate(&automatic), Err(INVALID));
}
