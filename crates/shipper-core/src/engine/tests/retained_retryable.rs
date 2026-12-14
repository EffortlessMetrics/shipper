use super::*;

fn cargo_invocations(path: &Path) -> usize {
    fs::read_to_string(path)
        .expect("fake Cargo log")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count()
}

#[test]
#[serial]
fn retained_retryable_visible_resume_preserves_attempts_without_cargo() {
    for parallel in [false, true] {
        for ambiguous_then_absent in [false, true] {
            let td = tempdir().expect("tempdir");
            let bin = td.path().join("bin");
            write_fake_tools(&bin);
            let cargo_log = td.path().join("cargo.log");
            let mut env_vars = fake_program_env_vars(&bin);
            env_vars.extend([
                ("SHIPPER_CARGO_EXIT", Some("1".to_string())),
                ("SHIPPER_CARGO_STDOUT", Some(String::new())),
                (
                    "SHIPPER_CARGO_STDERR",
                    Some(if ambiguous_then_absent {
                        String::new()
                    } else {
                        "connection refused".to_string()
                    }),
                ),
                (
                    "SHIPPER_CARGO_ARGS_LOG",
                    Some(cargo_log.to_string_lossy().to_string()),
                ),
            ]);
            temp_env::with_vars(env_vars, || {
                // The first invocation reaches Cargo and genuinely retains a
                // Retryable failure. An ambiguous outcome requires only its
                // conclusive reconciliation; an ordinary retryable error also
                // gets the existing final-chance readiness check.
                let mut statuses = vec![404, 404];
                if !ambiguous_then_absent {
                    statuses.push(404);
                }
                statuses.push(200);
                let expected_requests = statuses.len();
                let server = spawn_registry_server(
                    std::collections::BTreeMap::from([(
                        "/api/v1/crates/demo/0.1.0".to_string(),
                        statuses
                            .into_iter()
                            .map(|status| (status, "{}".to_string()))
                            .collect(),
                    )]),
                    expected_requests,
                );
                let ws = planned_workspace(td.path(), server.base_url.clone());
                let state_dir = td.path().join(".shipper");
                let mut opts = default_opts(state_dir.clone());
                opts.parallel.enabled = parallel;
                opts.max_attempts = 1;
                opts.readiness.max_total_wait = Duration::ZERO;

                run_publish(&ws, &opts, &mut CollectingReporter::default())
                    .expect_err("first invocation must retain a retryable failure");
                let before = state::load_state(&state_dir)
                    .expect("load retained state")
                    .expect("retained state");
                assert!(matches!(
                    before.packages["demo@0.1.0"].state,
                    PackageState::Failed {
                        class: ErrorClass::Retryable,
                        ..
                    }
                ));
                assert_eq!(before.packages["demo@0.1.0"].attempts, 1);
                assert_eq!(cargo_invocations(&cargo_log), 1);
                let events_path = events::events_path(&state_dir);
                let previous_events = fs::read(&events_path).expect("retained events");

                // Raising the cumulative ceiling admits a controlled-stop
                // resume, but must not force a new upload when already visible.
                opts.max_attempts = 2;
                let receipt = run_resume(&ws, &opts, &mut CollectingReporter::default())
                    .expect("visible retained version completes without another upload");
                assert_eq!(
                    cargo_invocations(&cargo_log),
                    1,
                    "resume must check visibility before dispatching Cargo"
                );
                let after = state::load_state(&state_dir)
                    .expect("load final state")
                    .expect("final state");
                assert_eq!(after.packages["demo@0.1.0"].attempts, 1);
                assert_eq!(
                    serde_json::to_value(&after.attempt_history).expect("final attempt history"),
                    serde_json::to_value(&before.attempt_history).expect("prior attempt history"),
                    "skipping must retain the original attempt details"
                );
                assert!(matches!(
                    &after.packages["demo@0.1.0"].state,
                    PackageState::Skipped { reason } if reason == "already published"
                ));
                assert!(matches!(receipt.execution_result, ExecutionResult::Success));
                assert_eq!(receipt.packages[0].attempts, 1);
                assert!(matches!(
                    &receipt.packages[0].state,
                    PackageState::Skipped { reason } if reason == "already published"
                ));
                assert!(state::receipt_path(&state_dir).exists());
                let final_events = fs::read(&events_path).expect("final events");
                assert!(final_events.starts_with(&previous_events));
                let new_events: Vec<crate::types::PublishEvent> =
                    std::str::from_utf8(&final_events[previous_events.len()..])
                        .expect("new events UTF-8")
                        .lines()
                        .map(|line| serde_json::from_str(line).expect("new event"))
                        .collect();
                assert!(
                    !new_events.iter().any(|event| matches!(
                        event.event_type,
                        EventType::PackageAttempted { .. }
                    ))
                );
                assert_eq!(
                    new_events
                        .iter()
                        .filter(|event| matches!(
                            &event.event_type,
                            EventType::PackageSkipped { reason } if reason == "already published"
                        ))
                        .count(),
                    1
                );
                assert_eq!(
                    server.seen.lock().expect("requests").len(),
                    expected_requests
                );
                server.join();
            });
        }
    }
}

#[test]
#[serial]
fn retained_retryable_unconfirmed_resume_keeps_existing_retry_policy() {
    for parallel in [false, true] {
        for precheck_status in [404, 500] {
            let td = tempdir().expect("tempdir");
            let bin = td.path().join("bin");
            write_fake_tools(&bin);
            let cargo_log = td.path().join("cargo.log");
            let server = spawn_registry_server(
                std::collections::BTreeMap::from([(
                    "/api/v1/crates/demo/0.1.0".to_string(),
                    vec![404, 404, 404, precheck_status, 200]
                        .into_iter()
                        .map(|status| (status, "{}".to_string()))
                        .collect(),
                )]),
                5,
            );
            let ws = planned_workspace(td.path(), server.base_url.clone());
            let state_dir = td.path().join(".shipper");
            let mut opts = default_opts(state_dir.clone());
            opts.parallel.enabled = parallel;
            opts.max_attempts = 1;
            opts.readiness.max_total_wait = Duration::ZERO;
            with_test_env(
                &bin,
                vec![
                    ("SHIPPER_CARGO_EXIT", Some("1".to_string())),
                    ("SHIPPER_CARGO_STDOUT", Some(String::new())),
                    (
                        "SHIPPER_CARGO_STDERR",
                        Some("connection refused".to_string()),
                    ),
                    (
                        "SHIPPER_CARGO_ARGS_LOG",
                        Some(cargo_log.to_string_lossy().to_string()),
                    ),
                ],
                || {
                    run_publish(&ws, &opts, &mut CollectingReporter::default())
                        .expect_err("retain first retryable failure");
                },
            );
            let before_resume = state::load_state(&state_dir)
                .expect("load retained state")
                .expect("retained state");
            let [original_attempt] = before_resume.attempt_history.as_slice() else {
                panic!("expected a single retained attempt");
            };
            assert_eq!(original_attempt.attempt, 1);
            assert_eq!(original_attempt.error_class, Some(ErrorClass::Retryable));
            assert!(original_attempt.next_attempt_at.is_none());
            let event_path = crate::state::events::events_path(&state_dir);
            let original_events = fs::read(&event_path).expect("retained events");
            opts.max_attempts = 2;
            with_test_env(
                &bin,
                vec![
                    ("SHIPPER_CARGO_EXIT", Some("0".to_string())),
                    ("SHIPPER_CARGO_STDOUT", Some(String::new())),
                    ("SHIPPER_CARGO_STDERR", Some(String::new())),
                    (
                        "SHIPPER_CARGO_ARGS_LOG",
                        Some(cargo_log.to_string_lossy().to_string()),
                    ),
                ],
                || {
                    let mut reporter = CollectingReporter::default();
                    let receipt = run_resume(&ws, &opts, &mut reporter)
                        .expect("known retryable work retains its existing retry policy");
                    assert_eq!(receipt.packages[0].attempts, 2);
                    assert!(matches!(receipt.packages[0].state, PackageState::Published));
                    assert_eq!(cargo_invocations(&cargo_log), 2);
                    let live = state::load_state(&state_dir)
                        .expect("load resumed state")
                        .expect("resumed state");
                    let [first, second] = live.attempt_history.as_slice() else {
                        panic!("expected exactly one detail per Cargo attempt");
                    };
                    assert_eq!(first, original_attempt);
                    assert_eq!(second.attempt, 2);
                    assert!(second.error_class.is_none());
                    assert!(
                        fs::read(&event_path)
                            .expect("resumed events")
                            .starts_with(&original_events)
                    );
                    let replay = crate::state::rebuild::rebuild_state_from_events(
                        &event_path,
                        crate::state::rebuild::StateRebuildOptions::new(live.registry.clone()),
                    )
                    .expect("replay resumed events");
                    assert_eq!(replay.attempt_history, live.attempt_history);
                    assert_eq!(
                        reporter.warns.iter().any(|message| {
                            message.contains("existing-version check failed before publish")
                        }),
                        precheck_status == 500,
                        "an unavailable precheck must be reported honestly"
                    );
                },
            );
            assert_eq!(server.seen.lock().expect("requests").len(), 5);
            server.join();
        }
    }
}

#[test]
#[serial]
fn retained_permanent_failure_does_not_gain_retryable_visibility_shortcut() {
    for parallel in [false, true] {
        let td = tempdir().expect("tempdir");
        let bin = td.path().join("bin");
        write_fake_tools(&bin);
        let cargo_log = td.path().join("cargo.log");
        let server = spawn_registry_server(
            std::collections::BTreeMap::from([(
                "/api/v1/crates/demo/0.1.0".to_string(),
                vec![404, 404, 200]
                    .into_iter()
                    .map(|status| (status, "{}".to_string()))
                    .collect(),
            )]),
            3,
        );
        let ws = planned_workspace(td.path(), server.base_url.clone());
        let state_dir = td.path().join(".shipper");
        let mut opts = default_opts(state_dir.clone());
        opts.parallel.enabled = parallel;
        opts.max_attempts = 3;
        opts.readiness.max_total_wait = Duration::ZERO;
        with_test_env(
            &bin,
            vec![
                ("SHIPPER_CARGO_EXIT", Some("1".to_string())),
                ("SHIPPER_CARGO_STDOUT", Some(String::new())),
                (
                    "SHIPPER_CARGO_STDERR",
                    Some("permission denied".to_string()),
                ),
                (
                    "SHIPPER_CARGO_ARGS_LOG",
                    Some(cargo_log.to_string_lossy().to_string()),
                ),
            ],
            || {
                run_publish(&ws, &opts, &mut CollectingReporter::default())
                    .expect_err("permanent failure stops without automatic retries");
            },
        );
        assert_eq!(cargo_invocations(&cargo_log), 1);
        let retained = state::load_state(&state_dir)
            .expect("load permanent failure")
            .expect("state");
        assert!(matches!(
            retained.packages["demo@0.1.0"].state,
            PackageState::Failed {
                class: ErrorClass::Permanent,
                ..
            }
        ));

        // An explicit later invocation after the operator fixes the Cargo
        // failure retains its existing path. Permanent failures do not acquire
        // the new pre-attempt visibility shortcut for Retryable state.
        with_test_env(
            &bin,
            vec![
                ("SHIPPER_CARGO_EXIT", Some("0".to_string())),
                ("SHIPPER_CARGO_STDOUT", Some(String::new())),
                ("SHIPPER_CARGO_STDERR", Some(String::new())),
                (
                    "SHIPPER_CARGO_ARGS_LOG",
                    Some(cargo_log.to_string_lossy().to_string()),
                ),
            ],
            || {
                let receipt = run_resume(&ws, &opts, &mut CollectingReporter::default())
                    .expect("explicit invocation after simulated operator repair");
                assert_eq!(receipt.packages[0].attempts, 2);
                assert!(matches!(receipt.packages[0].state, PackageState::Published));
                assert_eq!(cargo_invocations(&cargo_log), 2);
            },
        );
        assert_eq!(server.seen.lock().expect("requests").len(), 3);
        server.join();
    }
}

const VISIBLE_INDEX: &str = r#"{"name":"demo","vers":"0.1.0"}"#;

fn retry_cargo_env(
    bin: &Path,
    cargo_log: &Path,
    stderr: &str,
) -> Vec<(&'static str, Option<String>)> {
    let mut env = fake_program_env_vars(bin);
    env.extend([
        ("SHIPPER_CARGO_EXIT", Some("1".to_string())),
        ("SHIPPER_CARGO_STDOUT", Some(String::new())),
        ("SHIPPER_CARGO_STDERR", Some(stderr.to_owned())),
        (
            "SHIPPER_CARGO_ARGS_LOG",
            Some(cargo_log.to_string_lossy().to_string()),
        ),
    ]);
    env
}

fn indexed_retry(
    parallel: bool,
    method: crate::types::ReadinessMethod,
    api: u16,
    index: (u16, &str),
    permanent: bool,
) {
    let td = tempdir().expect("tempdir");
    let bin = td.path().join("bin");
    write_fake_tools(&bin);
    let cargo_log = td.path().join("cargo.log");
    temp_env::with_vars(
        retry_cargo_env(
            &bin,
            &cargo_log,
            if permanent {
                "permission denied"
            } else {
                "connection refused"
            },
        ),
        || {
            // Produce an actual retained failure with the default API method.
            // On resume the operator also requires the sparse index. The final
            // API hit is a positive control for a later recovery after an error.
            let visible = index.1 == VISIBLE_INDEX || api == 200;
            let index_first = method == crate::types::ReadinessMethod::Index;
            // Only retryable failures get a final-chance readiness check.
            let initial = if permanent { 2 } else { 3 };
            let expected = initial
                + if index_first && index.1 == VISIBLE_INDEX {
                    1
                } else if visible {
                    2
                } else {
                    3
                };
            let server = spawn_registry_server(
                std::collections::BTreeMap::from([
                    (
                        "/api/v1/crates/demo/0.1.0".to_string(),
                        std::iter::repeat_n(404, initial)
                            .chain([api, 200])
                            .map(|status| (status, "{}".to_string()))
                            .collect(),
                    ),
                    (
                        "/de/mo/demo".to_string(),
                        vec![(index.0, index.1.to_string())],
                    ),
                ]),
                expected,
            );
            let ws = planned_workspace(td.path(), server.base_url.clone());
            let state_dir = td.path().join(".shipper");
            let mut opts = default_opts(state_dir.clone());
            opts.parallel.enabled = parallel;
            opts.max_attempts = 1;
            opts.readiness.max_total_wait = Duration::ZERO;
            run_publish(&ws, &opts, &mut CollectingReporter::default())
                .expect_err("retain Cargo failure");
            let load = || {
                state::load_state(&state_dir)
                    .expect("state")
                    .expect("retained failure")
            };
            let before = load();
            assert_eq!(cargo_invocations(&cargo_log), 1);
            let expected_class = if permanent {
                ErrorClass::Permanent
            } else {
                ErrorClass::Retryable
            };
            assert!(matches!(
                &before.packages["demo@0.1.0"].state,
                PackageState::Failed { class, .. } if class == &expected_class
            ));
            let path = events::events_path(&state_dir);
            let prefix = fs::read(&path).expect("prior events");
            opts.max_attempts = 2;
            opts.readiness.method = method;
            let result = run_resume(&ws, &opts, &mut CollectingReporter::default());
            assert_eq!(
                cargo_invocations(&cargo_log),
                1,
                "unexpected retry for {method:?} API {api} index {index:?}"
            );
            let receipt = if visible {
                result.expect("published version must be skipped")
            } else {
                result.expect_err("unknown index must not authorize another retry");
                assert!(
                    !fs::read_to_string(&path)
                        .unwrap()
                        .contains("execution_stopped")
                );
                assert_eq!(load().attempt_history, before.attempt_history);
                let replay = crate::state::rebuild::rebuild_state_from_events(
                    &path,
                    crate::state::rebuild::StateRebuildOptions::new(before.registry.clone()),
                )
                .expect("rebuild refused retry");
                assert_eq!(
                    replay.packages["demo@0.1.0"].state,
                    before.packages["demo@0.1.0"].state
                );
                run_resume(&ws, &opts, &mut CollectingReporter::default())
                    .expect("a later positive API observation permits recovery")
            };
            assert_eq!(cargo_invocations(&cargo_log), 1);
            assert_eq!(receipt.packages[0].attempts, 1);
            assert!(
                receipt.packages[0]
                    .evidence
                    .readiness_checks
                    .last()
                    .is_some_and(|check| check.visible)
            );
            assert!(matches!(
                &receipt.packages[0].state,
                PackageState::Skipped { reason } if reason == "already published"
            ));
            assert_eq!(load().attempt_history, before.attempt_history);
            let log = fs::read(&path).expect("events");
            assert!(log.starts_with(&prefix));
            assert!(
                !std::str::from_utf8(&log[prefix.len()..])
                    .unwrap()
                    .contains("package_attempted")
            );
            let requested = server.seen.lock().unwrap().clone();
            assert_eq!(requested.len(), expected);
            assert_eq!(
                requested[if index_first { initial } else { initial + 1 }],
                "/de/mo/demo"
            );
            server.join();
        },
    );
}

#[test]
#[serial]
fn retained_retry_observes_positive_index_even_if_api_is_stale_or_unavailable() {
    use crate::types::ReadinessMethod::{Both, Index};
    for parallel in [false, true] {
        for (method, api) in [(Both, 404), (Both, 503), (Index, 404)] {
            indexed_retry(parallel, method, api, (200, VISIBLE_INDEX), false);
        }
        indexed_retry(parallel, Index, 200, (404, ""), false);
    }
}

#[test]
#[serial]
fn retained_retry_does_not_turn_an_unknown_index_into_a_new_attempt() {
    for parallel in [false, true] {
        for index in [
            (503, ""),
            (200, r#"{"name":"demo","vers":"broken"}"#),
            (200, r#"{"name":"peer","vers":"0.1.0"}"#),
            (200, r#"{"name":"peer","vers":"0.2.0"}"#),
        ] {
            indexed_retry(
                parallel,
                crate::types::ReadinessMethod::Both,
                404,
                index,
                false,
            );
        }
    }
}

#[test]
#[serial]
fn indexed_explicit_retry_after_permanent_failure_checks_before_upload() {
    use crate::types::ReadinessMethod::{Both, Index};
    for parallel in [false, true] {
        indexed_retry(parallel, Both, 404, (200, VISIBLE_INDEX), true);
        indexed_retry(parallel, Index, 200, (404, ""), true);
        indexed_retry(parallel, Both, 404, (503, ""), true);
    }
}

#[test]
#[serial]
fn indexed_retry_checks_again_after_backoff_before_creating_an_attempt() {
    for parallel in [false, true] {
        for (status, body) in [(200, VISIBLE_INDEX), (503, ""), (404, "")] {
            let td = tempdir().expect("tempdir");
            let bin = td.path().join("bin");
            write_fake_tools(&bin);
            let cargo_log = td.path().join("cargo.log");
            temp_env::with_vars(
                retry_cargo_env(&bin, &cargo_log, "connection refused"),
                || {
                    // A retry is scheduled after Cargo fails and the API reports
                    // absence. Only the second index observation changes.
                    let expected = if status == 200 { 5 } else { 6 };
                    let server = spawn_registry_server(
                        std::collections::BTreeMap::from([
                            (
                                "/api/v1/crates/demo/0.1.0".to_owned(),
                                [404, 404, 404, 200]
                                    .map(|code| (code, "{}".to_owned()))
                                    .to_vec(),
                            ),
                            (
                                "/de/mo/demo".to_owned(),
                                vec![(404, "".to_owned()), (status, body.to_owned())],
                            ),
                        ]),
                        expected,
                    );
                    let ws = planned_workspace(td.path(), server.base_url.clone());
                    let dir = td.path().join(".shipper");
                    let mut opts = default_opts(dir.clone());
                    opts.parallel.enabled = parallel;
                    opts.readiness.method = crate::types::ReadinessMethod::Both;
                    opts.readiness.max_total_wait = Duration::ZERO;
                    let res = run_publish(&ws, &opts, &mut CollectingReporter::default());
                    let receipt = if status == 503 {
                        res.expect_err("registry failure during backoff must prevent retry");
                        assert_eq!(cargo_invocations(&cargo_log), 1);
                        run_resume(&ws, &opts, &mut CollectingReporter::default())
                            .expect("later API confirmation")
                    } else {
                        res.expect("visible version")
                    };
                    let attempts = if status == 404 { 2 } else { 1 };
                    assert_eq!(receipt.packages[0].attempts, attempts);
                    assert_eq!(cargo_invocations(&cargo_log), attempts as usize);
                    let live = state::load_state(&dir).unwrap().unwrap();
                    assert_eq!(live.attempt_history.len(), attempts as usize);
                    assert!(live.attempt_history[0].next_attempt_at.is_some());
                    let replay = crate::state::rebuild::rebuild_state_from_events(
                        &events::events_path(&dir),
                        crate::state::rebuild::StateRebuildOptions::new(live.registry.clone()),
                    )
                    .expect("backoff events must rebuild");
                    assert_eq!(live.attempt_history, replay.attempt_history);
                    assert_eq!(
                        live.packages["demo@0.1.0"].state,
                        replay.packages["demo@0.1.0"].state
                    );
                    assert_eq!(server.seen.lock().unwrap().len(), expected);
                    server.join();
                },
            );
        }
    }
}

#[test]
#[serial]
fn pending_upload_needs_confirmed_absence_with_index_checks() {
    for parallel in [false, true] {
        let td = tempdir().expect("tempdir");
        let bin = td.path().join("bin");
        write_fake_tools(&bin);
        let cargo_log = td.path().join("cargo.log");
        temp_env::with_vars(
            retry_cargo_env(&bin, &cargo_log, "connection refused"),
            || {
                let server = spawn_registry_server(
                    std::collections::BTreeMap::from([
                        (
                            "/api/v1/crates/demo/0.1.0".to_owned(),
                            vec![(503, String::new()), (404, String::new())],
                        ),
                        (
                            "/de/mo/demo".to_owned(),
                            vec![(404, String::new()), (200, VISIBLE_INDEX.to_owned())],
                        ),
                    ]),
                    4,
                );
                let ws = planned_workspace(td.path(), server.base_url.clone());
                let dir = td.path().join(".shipper");
                let mut opts = default_opts(dir.clone());
                opts.parallel.enabled = parallel;
                opts.readiness.method = crate::types::ReadinessMethod::Both;
                run_publish(&ws, &opts, &mut CollectingReporter::default())
                    .expect_err("unknown API and absent index do not prove absence");
                assert!(!cargo_log.exists());
                let retained = state::load_state(&dir).unwrap().unwrap();
                assert!(retained.attempt_history.is_empty());
                assert!(
                    !fs::read_to_string(events::events_path(&dir))
                        .unwrap()
                        .contains("execution_stopped")
                );
                assert_eq!(retained.packages["demo@0.1.0"].state, PackageState::Pending);
                let receipt = run_resume(&ws, &opts, &mut CollectingReporter::default())
                    .expect("later index confirmation");
                assert!(matches!(
                    receipt.packages[0].state,
                    PackageState::Skipped { .. }
                ));
                assert_eq!(receipt.packages[0].attempts, 0);
                assert!(!cargo_log.exists());
                assert_eq!(server.seen.lock().unwrap().len(), 4);
                server.join();
            },
        );
    }
}

#[test]
#[serial]
fn visibility_after_backoff_preserves_the_prior_negative_and_the_positive_receipt() {
    for parallel in [false, true] {
        let td = tempdir().expect("tempdir");
        let bin = td.path().join("bin");
        write_fake_tools(&bin);
        let log = td.path().join("cargo.log");
        // Empty diagnostics on exit 1 require reconciliation before retry.
        let env = retry_cargo_env(&bin, &log, "");
        temp_env::with_vars(env, || {
            let server = spawn_registry_server(
                std::collections::BTreeMap::from([
                    (
                        "/api/v1/crates/demo/0.1.0".to_owned(),
                        vec![(404, String::new())],
                    ),
                    (
                        "/de/mo/demo".to_owned(),
                        vec![
                            (404, String::new()),
                            (404, String::new()),
                            (200, VISIBLE_INDEX.to_owned()),
                        ],
                    ),
                ]),
                6,
            );
            let ws = planned_workspace(td.path(), server.base_url.clone());
            let dir = td.path().join(".shipper");
            let mut opts = default_opts(dir.clone());
            opts.parallel.enabled = parallel;
            opts.readiness.method = crate::types::ReadinessMethod::Both;
            opts.readiness.max_total_wait = Duration::ZERO;
            let receipt = run_publish(&ws, &opts, &mut CollectingReporter::default())
                .expect("version appeared during backoff");
            let package = &receipt.packages[0];
            assert_eq!(cargo_invocations(&log), 1);
            assert_eq!(package.attempts, 1);
            assert_eq!(package.state, PackageState::Published);
            assert_eq!(
                package
                    .evidence
                    .readiness_checks
                    .iter()
                    .map(|check| check.visible)
                    .collect::<Vec<_>>(),
                [false, true]
            );
            let live = state::load_state(&dir).unwrap().unwrap();
            let replay = crate::state::rebuild::rebuild_state_from_events(
                &events::events_path(&dir),
                crate::state::rebuild::StateRebuildOptions::new(live.registry.clone()),
            )
            .expect("replay");
            assert_eq!(live.attempt_history, replay.attempt_history);
            assert_eq!(replay.packages["demo@0.1.0"].state, PackageState::Published);
            assert_eq!(server.seen.lock().unwrap().len(), 6);
            server.join();
        });
    }
}

#[test]
#[serial]
fn controlled_stop_survives_a_failed_precheck_until_the_registry_recovers() {
    for parallel in [false, true] {
        // Seed an exhausted suffix, then encounter an earlier pending peer
        // while recovering the complete plan.
        for (peer, after_backoff) in [(false, false), (true, false), (true, true)] {
            let td = tempdir().expect("tempdir");
            let bin = td.path().join("bin");
            write_fake_tools(&bin);
            let log = td.path().join("cargo.log");
            temp_env::with_vars(retry_cargo_env(&bin, &log, ""), || {
                let waiting = if peer { "peer" } else { "demo" };
                let mut routes = std::collections::BTreeMap::from([
                    (
                        "/api/v1/crates/demo/0.1.0".to_owned(),
                        vec![(404, String::new()); 2],
                    ),
                    (
                        format!("/{}/{}/{waiting}", &waiting[..2], &waiting[2..]),
                        vec![(503, String::new())],
                    ),
                ]);
                let api = |name: &str| format!("/api/v1/crates/{name}/0.1.0");
                routes
                    .entry(api(waiting))
                    .or_default()
                    .push((404, String::new()));
                if after_backoff {
                    routes
                        .get_mut("/pe/er/peer")
                        .unwrap()
                        .insert(0, (404, String::new()));
                    routes
                        .get_mut(&api(waiting))
                        .unwrap()
                        .extend(vec![(404, String::new()); 2]);
                }
                let mut packages = vec![("demo", "0.1.0")];
                if peer {
                    packages.insert(0, ("peer", "0.1.0"));
                }
                for (name, _) in &packages {
                    routes
                        .entry(api(name))
                        .or_default()
                        .push((200, String::new()));
                }
                let probes = if after_backoff { 7 } else { 4 };
                let uploads = if after_backoff { 2 } else { 1 };
                let expected = probes + packages.len();
                let server = spawn_registry_server(routes, expected);
                let mut ws = multi_package_workspace(td.path(), server.base_url.clone(), packages);
                if peer {
                    ws.plan
                        .dependencies
                        .insert("demo".into(), vec!["peer".into()]);
                }
                let dir = td.path().join(".shipper");
                let path = events::events_path(&dir);
                let mut opts = default_opts(dir.clone());
                opts.parallel.enabled = parallel;
                opts.readiness.max_total_wait = Duration::ZERO;
                opts.max_attempts = 1;
                opts.resume_from = peer.then(|| "demo".to_owned());
                let seed = run_publish(&ws, &opts, &mut CollectingReporter::default())
                    .expect_err("ambiguous exit with conclusive absence and exhausted ceiling");
                assert!(matches!(
                    classify_publish_stop(&seed),
                    Some(PublishStopClassification::RecoverableNotPublished {
                        evidence_consistent: true
                    })
                ));
                let before = state::load_state(&dir).unwrap().unwrap();
                let report = fs::read(state::reconciliation_path(&dir)).unwrap();
                let prefix = fs::read(&path).unwrap();
                opts.max_attempts = 2;
                opts.readiness.method = crate::types::ReadinessMethod::Both;
                opts.resume_from = None;
                // A peer can also reach the guard with an ordinary retry pending.
                let refusal =
                    temp_env::with_var("SHIPPER_CARGO_STDERR", Some("connection refused"), || {
                        run_resume(&ws, &opts, &mut CollectingReporter::default())
                    })
                    .expect_err("index unavailable");
                assert!(
                    format!("{refusal:#}").contains("inconclusive before upload"),
                    "{refusal:#}"
                );
                assert!(classify_publish_stop(&refusal).is_none());
                assert_eq!(cargo_invocations(&log), uploads);
                assert_eq!(server.seen.lock().unwrap().len(), probes);
                let after = state::load_state(&dir).unwrap().unwrap();
                assert!(after.attempt_history.starts_with(&before.attempt_history));
                assert_eq!(after.attempt_history.len(), uploads);
                if after_backoff {
                    assert!(matches!(
                        after.packages["peer@0.1.0"].state,
                        PackageState::Pending
                    ));
                    assert!(
                        after
                            .attempt_history
                            .last()
                            .unwrap()
                            .next_attempt_at
                            .is_some()
                    );
                }
                assert_eq!(fs::read(state::reconciliation_path(&dir)).unwrap(), report);
                let current = fs::read(&path).unwrap();
                assert!(current.starts_with(&prefix));
                let suffix = std::str::from_utf8(&current[prefix.len()..]).unwrap();
                assert!(!suffix.contains("publish_reconciled"));
                assert_eq!(suffix.contains("package_attempted"), after_backoff);
                assert!(controlled_stop_evidence_consistent(&dir, &path, &after));
                assert!(!state::receipt_path(&dir).exists());
                if after_backoff {
                    // A pending peer has an ordinary backoff in the event
                    // stream. It cannot conceal missing evidence for demo.
                    let location = state::reconciliation_path(&dir);
                    let mut empty: serde_json::Value = serde_json::from_slice(&report).unwrap();
                    empty["records"] = serde_json::json!([]);
                    fs::rename(&location, location.with_extension("original")).unwrap();
                    for missing in [true, false] {
                        if !missing {
                            fs::write(&location, serde_json::to_vec(&empty).unwrap()).unwrap();
                        }
                        let cause = anyhow::anyhow!("index unavailable").context(
                            execute_package::InconclusivePrecheck {
                                package: "peer@0.1.0".into(),
                                method: crate::types::ReadinessMethod::Both,
                            },
                        );
                        let failure = publish::finalize::record_recoverable_stop(
                            cause,
                            &dir,
                            &path,
                            &mut events::EventLog::new(),
                            &after,
                            &mut CollectingReporter::default(),
                        )
                        .unwrap();
                        assert!(is_stop_evidence_failure(&failure), "{failure:#}");
                        assert_eq!(fs::read(&path).unwrap(), current);
                    }
                    fs::write(&location, &report).unwrap();
                }
                let recovered = run_resume(&ws, &opts, &mut CollectingReporter::default())
                    .expect("healthy API should allow safe recovery");
                let demo = recovered
                    .packages
                    .iter()
                    .find(|p| p.name == "demo")
                    .unwrap();
                assert_eq!(demo.attempts, 1);
                assert!(matches!(demo.state, PackageState::Skipped { .. }));
                assert_eq!(cargo_invocations(&log), uploads);
                assert_eq!(server.seen.lock().unwrap().len(), expected);
                server.join();
            });
        }
    }
}

#[test]
#[serial]
fn parallel_refusal_keeps_a_stop_exhausted_in_the_same_wave() {
    let td = tempdir().expect("tempdir");
    let bin = td.path().join("bin");
    write_fake_tools(&bin);
    let log = td.path().join("cargo.log");
    temp_env::with_vars(retry_cargo_env(&bin, &log, ""), || {
        let server = spawn_registry_server(
            std::collections::BTreeMap::from([
                (
                    "/api/v1/crates/demo/0.1.0".to_owned(),
                    [404, 404, 200]
                        .map(|status| (status, String::new()))
                        .to_vec(),
                ),
                ("/de/mo/demo".to_owned(), vec![(404, String::new())]),
                (
                    "/api/v1/crates/peer/0.1.0".to_owned(),
                    [404, 200].map(|status| (status, String::new())).to_vec(),
                ),
                ("/pe/er/peer".to_owned(), vec![(503, String::new())]),
            ]),
            8,
        );
        let ws = multi_package_workspace(
            td.path(),
            server.base_url.clone(),
            vec![("demo", "0.1.0"), ("peer", "0.1.0")],
        );
        let dir = td.path().join(".shipper");
        let mut opts = default_opts(dir.clone());
        opts.parallel.enabled = true;
        opts.parallel.max_concurrent = 2;
        opts.readiness.max_total_wait = Duration::ZERO;
        opts.readiness.method = crate::types::ReadinessMethod::Both;
        opts.max_attempts = 1;
        let refusal = run_publish(&ws, &opts, &mut CollectingReporter::default())
            .expect_err("peer unavailable while demo exhausts its budget");
        assert!(format!("{refusal:#}").contains("peer@0.1.0: registry visibility is inconclusive"));
        assert!(classify_publish_stop(&refusal).is_none());
        assert_eq!(cargo_invocations(&log), 1);
        let retained = state::load_state(&dir).unwrap().unwrap();
        let path = events::events_path(&dir);
        assert!(controlled_stop_evidence_consistent(&dir, &path, &retained));
        assert_eq!(retained.packages["demo@0.1.0"].attempts, 1);
        assert_eq!(retained.packages["peer@0.1.0"].attempts, 0);
        let prior = fs::read(&path).unwrap();
        run_resume(&ws, &opts, &mut CollectingReporter::default())
            .expect_err("the original ceiling is still exhausted");
        assert_eq!(fs::read(&path).unwrap(), prior);
        assert_eq!(server.seen.lock().unwrap().len(), 6);
        opts.max_attempts = 2;
        let recovered = run_resume(&ws, &opts, &mut CollectingReporter::default())
            .expect("fresh API confirmation");
        assert!(
            recovered
                .packages
                .iter()
                .all(|p| matches!(p.state, PackageState::Skipped { .. }))
        );
        assert_eq!(cargo_invocations(&log), 1);
        assert_eq!(server.seen.lock().unwrap().len(), 8);
        server.join();
    });
}

#[test]
#[serial]
fn scope_edge_mixed_workers_must_not_orphan_a_stopped_peer() {
    let td = tempdir().unwrap();
    let bin = td.path().join("bin");
    write_fake_tools(&bin);
    let log = td.path().join("cargo.log");
    temp_env::with_vars(retry_cargo_env(&bin, &log, ""), || {
        let server = spawn_registry_server(
            std::collections::BTreeMap::from([
                (
                    "/api/v1/crates/demo/0.1.0".to_owned(),
                    [404, 404, 200].map(|s| (s, String::new())).to_vec(),
                ),
                (
                    "/api/v1/crates/peer/0.1.0".to_owned(),
                    [404, 503, 200].map(|s| (s, String::new())).to_vec(),
                ),
            ]),
            6,
        );
        let ws = multi_package_workspace(
            td.path(),
            server.base_url.clone(),
            vec![("demo", "0.1.0"), ("peer", "0.1.0")],
        );
        let dir = td.path().join(".shipper");
        let mut opts = default_opts(dir.clone());
        opts.parallel.enabled = true;
        opts.parallel.max_concurrent = 2;
        opts.readiness.max_total_wait = Duration::ZERO;
        opts.max_attempts = 1;
        let seed = run_publish(&ws, &opts, &mut CollectingReporter::default())
            .expect_err("one confirmed absence and one unknown observation");
        assert!(
            matches!(
                classify_publish_stop(&seed),
                Some(PublishStopClassification::StillUnknown { .. })
            ),
            "{seed:#}"
        );
        let before = fs::read(events::events_path(&dir)).unwrap();
        opts.parallel.enabled = false;
        opts.max_attempts = 2;
        opts.resume_from = Some("peer".into());
        let refusal = run_resume(&ws, &opts, &mut CollectingReporter::default())
            .expect_err("scope must include the unresolved absence even with another blocker");
        assert!(is_publish_admission_error(&refusal), "{refusal:#}");
        assert_eq!(fs::read(events::events_path(&dir)).unwrap(), before);
        assert_eq!(server.seen.lock().unwrap().len(), 4);
        opts.resume_from = None;
        let receipt = run_resume(&ws, &opts, &mut CollectingReporter::default())
            .expect("both packages now visible");
        assert_eq!(receipt.execution_result, ExecutionResult::Success);
        assert_eq!(cargo_invocations(&log), 2);
        assert_eq!(server.seen.lock().unwrap().len(), 6);
        server.join();
    });
}

#[test]
#[serial]
fn retained_ambiguity_absent_from_index_rechecks_api_before_cargo() {
    for parallel in [false, true] {
        let td = tempdir().unwrap();
        let bin = td.path().join("bin");
        write_fake_tools(&bin);
        let log = td.path().join("cargo.log");
        temp_env::with_vars(retry_cargo_env(&bin, &log, ""), || {
            let server = spawn_registry_server(
                std::collections::BTreeMap::from([
                    (
                        "/api/v1/crates/demo/0.1.0".to_owned(),
                        [404, 503, 200].map(|s| (s, String::new())).to_vec(),
                    ),
                    ("/de/mo/demo".to_owned(), vec![(404, String::new())]),
                ]),
                5,
            );
            let ws = planned_workspace(td.path(), server.base_url.clone());
            let dir = td.path().join(".shipper");
            let mut opts = default_opts(dir.clone());
            opts.parallel.enabled = parallel;
            opts.readiness.max_total_wait = Duration::ZERO;
            opts.max_attempts = 1;
            run_publish(&ws, &opts, &mut CollectingReporter::default()).unwrap_err();
            let before = state::load_state(&dir).unwrap().unwrap();
            assert!(matches!(
                before.packages["demo@0.1.0"].state,
                PackageState::Ambiguous { .. }
            ));
            opts.max_attempts = 2;
            opts.readiness.method = crate::types::ReadinessMethod::Index;
            let receipt = run_resume(&ws, &opts, &mut CollectingReporter::default())
                .expect("a positive API response must prevent the next Cargo attempt");
            assert_eq!(receipt.execution_result, ExecutionResult::Success);
            assert_eq!(cargo_invocations(&log), 1);
            assert_eq!(
                state::load_state(&dir).unwrap().unwrap().attempt_history,
                before.attempt_history
            );
            let seen = server.seen.lock().unwrap().clone();
            let api = "/api/v1/crates/demo/0.1.0";
            let index = "/de/mo/demo";
            // Publish probes the API, then reconciles an unknown upload.
            // Resume reconciles via the index, then checks both sources.
            assert_eq!(
                seen.iter().map(String::as_str).collect::<Vec<_>>(),
                [api, api, index, index, api]
            );
            server.join();
        });
    }
}

#[test]
#[serial]
fn ordinary_indexed_failure_after_a_state_only_absence_can_resume() {
    for parallel in [false, true] {
        for repaired in [false, true] {
            let td = tempdir().unwrap();
            let bin = td.path().join("bin");
            write_fake_tools(&bin);
            let log = td.path().join("cargo.log");
            temp_env::with_vars(retry_cargo_env(&bin, &log, "connection refused"), || {
                let index = "/de/mo/demo";
                let api = "/api/v1/crates/demo/0.1.0";
                let mut replies = vec![(404, String::new()); if repaired { 4 } else { 3 }];
                replies.push((200, VISIBLE_INDEX.to_owned()));
                let server = spawn_registry_server(
                    std::collections::BTreeMap::from([
                        (api.to_owned(), vec![(404, "{}".into())]),
                        (index.to_owned(), replies),
                    ]),
                    if repaired { 9 } else { 6 },
                );
                let ws = planned_workspace(td.path(), server.base_url.clone());
                let dir = td.path().join(".shipper");
                let mut opts = default_opts(dir.clone());
                opts.readiness.max_total_wait = Duration::ZERO;
                opts.readiness.method = crate::types::ReadinessMethod::Index;
                opts.parallel.enabled = parallel;
                opts.max_attempts = 2;
                // The original attempt predates this journal. Reconciliation
                // establishes absence before the first numbered event.
                let mut prior = init_state(&ws, &dir).unwrap();
                let key = "demo@0.1.0";
                let progress = prior.packages.get_mut(key).unwrap();
                progress.state = PackageState::Ambiguous {
                    message: "prior upload".into(),
                };
                progress.attempts = 1;
                state::save_state(&dir, &prior).unwrap();
                let mut expected = vec![index, index, api, api];
                if repaired {
                    temp_env::with_var("SHIPPER_CARGO_STDERR", Some("permission denied"), || {
                        run_resume(&ws, &opts, &mut CollectingReporter::default())
                    })
                    .expect_err("retain the permanent failure");
                    opts.max_attempts += 1;
                    expected.extend([index, api, api]);
                }
                let failed = run_resume(&ws, &opts, &mut CollectingReporter::default());
                let retained = state::load_state(&dir).unwrap().unwrap();
                let count = opts.max_attempts;
                assert!(
                    matches!(
                        retained.packages[key].state,
                        PackageState::Failed {
                            class: ErrorClass::Retryable,
                            ..
                        }
                    ),
                    "{failed:?}"
                );
                assert_eq!(retained.packages[key].attempts, count);
                assert_eq!(retained.attempt_history.len(), (count - 1) as usize);
                expected.push(index);
                assert_eq!(*server.seen.lock().unwrap(), expected);
                opts.max_attempts += 1;
                let receipt = run_resume(&ws, &opts, &mut CollectingReporter::default())
                    .expect("a later ordinary failure did not create a controlled stop");
                assert_eq!(receipt.execution_result, ExecutionResult::Success);
                assert_eq!(receipt.packages[0].attempts, count);
                assert_eq!(cargo_invocations(&log), (count - 1) as usize);
                assert_eq!(
                    state::load_state(&dir).unwrap().unwrap().attempt_history,
                    retained.attempt_history
                );
                expected.push(index);
                assert_eq!(*server.seen.lock().unwrap(), expected);
                server.join();
            });
        }
    }
}

#[test]
#[serial]
fn later_retry_after_operator_repair_supersedes_an_older_absence() {
    for parallel in [false, true] {
        let td = tempdir().unwrap();
        let bin = td.path().join("bin");
        write_fake_tools(&bin);
        let log = td.path().join("cargo.log");
        temp_env::with_vars(retry_cargo_env(&bin, &log, ""), || {
            let server = spawn_registry_server(
                std::collections::BTreeMap::from([(
                    "/api/v1/crates/demo/0.1.0".to_owned(),
                    [404, 404, 404, 404, 404, 404, 200]
                        .map(|s| (s, String::new()))
                        .to_vec(),
                )]),
                7,
            );
            let ws = planned_workspace(td.path(), server.base_url.clone());
            let dir = td.path().join(".shipper");
            let mut opts = default_opts(dir.clone());
            opts.parallel.enabled = parallel;
            opts.readiness.max_total_wait = Duration::ZERO;
            opts.max_attempts = 1;
            run_publish(&ws, &opts, &mut CollectingReporter::default()).unwrap_err();
            for (attempt, message, expected) in [
                (2, "permission denied", ErrorClass::Permanent),
                (3, "connection refused", ErrorClass::Retryable),
            ] {
                opts.max_attempts = attempt;
                temp_env::with_var("SHIPPER_CARGO_STDERR", Some(message), || {
                    run_resume(&ws, &opts, &mut CollectingReporter::default())
                })
                .unwrap_err();
                let progress = state::load_state(&dir).unwrap().unwrap();
                assert!(
                    matches!(&progress.packages["demo@0.1.0"].state, PackageState::Failed {class, ..} if class == &expected)
                );
                assert_eq!(progress.attempt_history.len(), attempt as usize);
            }
            opts.max_attempts = 4;
            let receipt = run_resume(&ws, &opts, &mut CollectingReporter::default())
                .expect("a later numbered failure must not require a stale controlled stop");
            assert_eq!(receipt.execution_result, ExecutionResult::Success);
            assert_eq!(cargo_invocations(&log), 3);
            assert_eq!(receipt.packages[0].attempts, 3);
            assert_eq!(server.seen.lock().unwrap().len(), 7);
            server.join();
        });
    }
}

#[test]
#[serial]
fn scope_edge_new_retry_does_not_reuse_an_older_absence() {
    for parallel in [false, true] {
        let td = tempdir().unwrap();
        let bin = td.path().join("bin");
        write_fake_tools(&bin);
        let log = td.path().join("cargo.log");
        temp_env::with_vars(retry_cargo_env(&bin, &log, ""), || {
            let server = spawn_registry_server(
                std::collections::BTreeMap::from([(
                    "/api/v1/crates/demo/0.1.0".to_owned(),
                    [404, 404, 404, 404, 404, 200]
                        .map(|s| (s, String::new()))
                        .to_vec(),
                )]),
                6,
            );
            let ws = planned_workspace(td.path(), server.base_url.clone());
            let dir = td.path().join(".shipper");
            let mut opts = default_opts(dir.clone());
            opts.parallel.enabled = parallel;
            opts.readiness.max_total_wait = Duration::ZERO;
            opts.max_attempts = 1;
            run_publish(&ws, &opts, &mut CollectingReporter::default()).unwrap_err();
            opts.max_attempts = 2;
            let later =
                temp_env::with_var("SHIPPER_CARGO_STDERR", Some("connection refused"), || {
                    run_resume(&ws, &opts, &mut CollectingReporter::default())
                });
            let progress = state::load_state(&dir).unwrap().unwrap();
            assert!(
                matches!(
                    progress.packages["demo@0.1.0"].state,
                    PackageState::Failed {
                        class: ErrorClass::Retryable,
                        ..
                    }
                ),
                "{later:?}"
            );
            assert_eq!(progress.attempt_history.len(), 2);
            opts.max_attempts = 3;
            let report_path = state::reconciliation_path(&dir);
            let original = fs::read(&report_path).unwrap();
            let mut foreign: serde_json::Value = serde_json::from_slice(&original).unwrap();
            foreign["registry"]["name"] = "other-target".into();
            fs::write(&report_path, serde_json::to_vec(&foreign).unwrap()).unwrap();
            let before = fs::read(events::events_path(&dir)).unwrap();
            let error = run_resume(&ws, &opts, &mut CollectingReporter::default())
                .expect_err("a foreign report cannot establish an earlier absence");
            assert!(is_publish_admission_error(&error), "{error:#}");
            assert_eq!(fs::read(events::events_path(&dir)).unwrap(), before);
            fs::write(&report_path, original).unwrap();
            let receipt = run_resume(&ws, &opts, &mut CollectingReporter::default())
                .expect("the latest attempt was an ordinary failure");
            assert_eq!(receipt.execution_result, ExecutionResult::Success);
            assert_eq!(cargo_invocations(&log), 2);
            assert_eq!(server.seen.lock().unwrap().len(), 6);
            server.join();
        });
    }
}
