use super::*;

const FIRST: &str = concat!(
    r#"{"timestamp":"2025-01-01T00:00:02Z","event_type":{"type":"execution_started"},"package":"all"}"#,
    "\n",
);
const NEXT: &str = concat!(
    r#"{"timestamp":"2025-01-01T00:00:01Z","event_type":{"type":"package_skipped","reason":"déjà publié 日本語 🚀"},"package":"demo@1.0.0"}"#,
    "\r\n",
);

#[test]
fn follow_retries_each_split_character_at_the_start_of_its_record() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("events.jsonl");
    let bytes = [FIRST, NEXT].concat();
    for split in (FIRST.len()..bytes.len()).filter(|&i| !bytes.is_char_boundary(i)) {
        fs::write(&path, &bytes.as_bytes()[..split])?;
        let mut out = Vec::new();
        let offset = write_event_lines_since(&path, 0, "json", &mut out)?;
        assert_eq!(offset, FIRST.len() as u64);
        assert_eq!(out, FIRST.as_bytes());
        assert_eq!(
            write_event_lines_since(&path, offset, "json", &mut out)?,
            offset
        );
        assert_eq!(out, FIRST.as_bytes());

        fs::OpenOptions::new()
            .append(true)
            .open(&path)?
            .write_all(&bytes.as_bytes()[split..])?;
        let end = write_event_lines_since(&path, offset, "json", &mut out)?;
        assert_eq!(end, bytes.len() as u64);
        assert_eq!(write_event_lines_since(&path, end, "json", &mut out)?, end);
        assert_eq!(String::from_utf8(out)?, bytes.replace("\r\n", "\n"));
    }
    Ok(())
}

#[test]
fn watch_keeps_the_complete_prefix_and_strict_inspection_still_fails() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("events.jsonl");
    let split = NEXT.find('🚀').expect("fixture contains a rocket") + 2;
    for prefix in ["", FIRST] {
        let bytes = [prefix.as_bytes(), &NEXT.as_bytes()[..split]].concat();
        fs::write(&path, &bytes)?;
        let events = read_status_watch_events(&path)?;
        assert_eq!(events.len(), prefix.lines().count());
        assert!(read_inspection_log(&path).is_err());
        assert_eq!(fs::read(&path)?, bytes);
        fs::OpenOptions::new()
            .append(true)
            .open(&path)?
            .write_all(&NEXT.as_bytes()[split..])?;
        let events = read_status_watch_events(&path)?;
        assert_eq!(events.len(), prefix.lines().count() + 1);
        let last = events.last().expect("completed event");
        assert!(
            matches!(&last.event_type, EventType::PackageSkipped { reason } if reason == "déjà publié 日本語 🚀")
        );
    }
    Ok(())
}

#[test]
fn live_readers_refuse_invalid_bytes_without_echoing_the_record() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("events.jsonl");
    // A newline after a truncated character, a bad continuation byte, and
    // an invalid earlier record followed by an otherwise deferrable tail.
    for invalid in [&b"\xf0\x9f\n"[..], b"\xe2x", b"\xff\n\xe2"] {
        let bytes = [FIRST.as_bytes(), b"private detail", invalid].concat();
        fs::write(&path, &bytes)?;
        let mut out = Vec::new();
        let follow = write_event_lines_since(&path, 0, "json", &mut out).unwrap_err();
        let watch = read_status_watch_events(&path).unwrap_err();
        for error in [follow, watch] {
            let detail = format!("{error:#}");
            assert!(detail.contains("events.jsonl"));
            assert!(!detail.contains("private detail"));
        }
        assert_eq!(out, FIRST.as_bytes());
    }
    Ok(())
}
