//! A pin's kind, on the daemon's side ([`olo_armada_proto::pin_kinds`]): one truth about it.
//! A pin that says a kind has, as its view, that kind's expansion of its data, made with the
//! kind's version it says; every road that sets its data (`PinSet`, `PinData`, its source's
//! run) makes its view again here, and a road that sets its view by hand (`PinSet` with a
//! view) clears its kind. Data that hasn't the kind's shape is refused whole, naming the
//! key (with both versions where the pin's view was made by another), and the pin stays as
//! it was. A kind is data, not power: what it makes is a view such as an agent could set
//! by hand, checked as any (its bounds as it is made, its size as a view's).

use olo_armada_proto::{PIN_MAX_BYTES, PinInfo, pin_kinds};

/// `pin`'s view become `view`: the folds of sections it no longer has go with them, so a
/// section of that id made later starts as it says.
pub(crate) fn view_set(pin: &mut PinInfo, view: serde_json::Value) {
    pin.view = view;
    let ids = olo_armada_proto::pin_view::section_ids(&pin.view);
    pin.folds.retain(|id, _| id.is_empty() || ids.contains(id));
}

/// `pin`'s view made again of its data by its kind, with this build's version of it, where
/// it says one: else, in words, why not, and the pin as it was.
pub(crate) fn made(pin: &mut PinInfo) -> Result<(), String> {
    let Some(name) = pin.kind.clone() else { return Ok(()) };
    let Some(kind) = pin_kinds::kind(&name) else {
        return Err(format!("pin `{}` is a {name}, a kind this host's Olo Agent Armada doesn't make ({}): set it again with --kind of one of them, or --view", pin.name, pin_kinds::names()));
    };
    let version = kind.version();
    let view = kind.expand(&pin.data).map_err(|why| {
        let shape = format!("its shape: oa pin kind {name}");
        match pin.kind_version {
            Some(was) if was != version => format!("pin `{}`'s data isn't a {name}'s of this host's version {version} (its view was made with version {was}): {why} ({shape})", pin.name),
            _ => format!("pin `{}`'s data isn't a {name}'s: {why} ({shape})", pin.name),
        }
    })?;
    let bytes = serde_json::to_vec(&view).map_or(usize::MAX, |v| v.len());
    if bytes > PIN_MAX_BYTES {
        return Err(format!("the view a {name} makes of this data would be more than {} KiB as JSON: less data", PIN_MAX_BYTES / 1024));
    }
    view_set(pin, view);
    pin.kind_version = Some(version);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use olo_armada_proto::pin_source::SourceAsk;
    use olo_armada_proto::presence::PlaceTab;
    use olo_armada_proto::{AgentManifest, AuthLevel, CallerContext, CliKind, PinInfo, Request, RpcReply, UserIdentity};
    use serde_json::{Value, json};

    use super::super::ArmadaEngine;
    use super::super::tests::{Present, agent_caller, ask, at, project, test_engine};

    /// Project `site` with b-1, a harness's agent, not started (a command is told nothing of
    /// its sources), working in the test's own folder.
    fn site(eng: &Arc<ArmadaEngine>, work: &std::path::Path) -> CallerContext {
        std::fs::create_dir_all(work).unwrap();
        project(eng, "site");
        let m = AgentManifest::minimal("site", "b-1", CliKind::Claude, work.to_str().unwrap());
        assert!(eng.handle(olo_armada_proto::RpcEnvelope { id: 1, caller: CallerContext::operator(), request: Request::AgentUpsert { manifest: m, start_now: false } }).ok);
        agent_caller(eng, "site", "b-1")
    }

    fn set(eng: &Arc<ArmadaEngine>, by: &CallerContext, kind: Option<&str>, view: Option<Value>, data: Option<Value>) -> RpcReply {
        ask(eng, by, Request::PinSet { tree_id: "site".into(), name: "work".into(), title: Some("Work".into()), view, data, owner: None, wide: None, pictures: None, look: false, kind: kind.map(Into::into) })
    }

    fn kept(eng: &Arc<ArmadaEngine>) -> PinInfo {
        eng.db.get_pin("site", "work").unwrap().unwrap()
    }

    /// Two groups, the second's id `web`.
    fn tracker() -> Value {
        json!({ "groups": [{ "title": "API", "id": "api", "items": [{ "text": "Billing endpoints", "state": "done", "who": "b-1" }] }, { "title": "Web", "id": "web", "items": [{ "text": "Checkout page" }] }] })
    }

    /// One truth about a pin's kind: set with a kind, its view is the kind's of its data;
    /// data that hasn't the kind's shape is refused whole, naming the key, by `oa pin data`
    /// and `oa pin set` alike, the pin as it was; data alone, set again, goes the kind's road
    /// (the folds of groups no longer there dropped as at any set); a view set by hand
    /// makes it a pin of no kind. (Faults: a pin that says a kind over a view that isn't
    /// the kind's of its data; bad data half-set; a fold left for a section gone.)
    #[test]
    fn a_kinds_pin_is_always_its_kinds_view_of_its_data() {
        let (eng, dir) = test_engine();
        let b1 = site(&eng, &dir.join("work"));
        let tracker_kind = olo_armada_proto::pin_kinds::kind("tracker").unwrap();
        let made = set(&eng, &b1, Some("tracker"), None, Some(tracker()));
        assert!(made.ok, "{:?}", made.error);
        let pin = kept(&eng);
        assert_eq!((pin.kind.as_deref(), pin.kind_version), (Some("tracker"), Some(tracker_kind.version())));
        assert_eq!(pin.view, tracker_kind.expand(&pin.data).unwrap());
        assert!(ask(&eng, &b1, Request::PinFold { tree_id: "site".into(), names: vec!["work".into()], fold: Some(true), ids: vec!["web".into()] }).ok);
        let folded = kept(&eng);
        assert_eq!(folded.folds.get("web"), Some(&true));

        // (Bad data, by either road: refused, naming the key, and nothing of it kept.)
        let bad = json!({ "groups": [{ "title": "API", "items": [{ "state": "done" }] }] });
        for (refused, words) in [
            (ask(&eng, &b1, Request::PinData { tree_id: "site".into(), name: "work".into(), data: bad.clone(), merge: false, look: false }), "groups[0].items[0]: needs “text”"),
            (set(&eng, &b1, None, None, Some(bad.clone())), "groups[0].items[0]: needs “text”"),
            // (Another kind, of data that isn't its: refused, as it is.)
            (set(&eng, &b1, Some("progress"), None, None), "the data: “groups” isn't one of its keys (note, steps)"),
        ] {
            let why = refused.error.unwrap_or_default();
            assert!(!refused.ok && why.contains(words), "{why}");
            assert_eq!(kept(&eng), folded, "a refused set changed the pin");
        }
        assert!(set(&eng, &b1, Some("progress"), Some(json!({ "type": "text", "text": "x" })), Some(json!({ "steps": [] }))).error.unwrap_or_default().contains("not both"));

        // (Its data alone, again: its kind's view of it, the fold of the group gone dropped.)
        let less = json!({ "groups": [{ "title": "API", "id": "api", "items": [] }] });
        assert!(set(&eng, &b1, None, None, Some(less.clone())).ok);
        let pin = kept(&eng);
        assert_eq!((pin.kind.as_deref(), &pin.view), (Some("tracker"), &tracker_kind.expand(&less).unwrap()));
        assert!(!pin.folds.contains_key("web"), "{:?}", pin.folds);

        // (A view by hand: a pin of no kind, whose data is its own again.)
        assert!(set(&eng, &b1, None, Some(json!({ "type": "text", "text": "{{note}}" })), None).ok);
        let pin = kept(&eng);
        assert_eq!((pin.kind, pin.kind_version), (None, None));
        assert!(ask(&eng, &b1, Request::PinData { tree_id: "site".into(), name: "work".into(), data: json!({ "note": "free" }), merge: false, look: false }).ok);
        assert_eq!(kept(&eng).view, json!({ "type": "text", "text": "{{note}}" }));
    }

    /// A pin made with a kind's older version: data that fits today's shape is made with
    /// today's view and version; data that doesn't is refused naming the key and both
    /// versions. (Fault: a pin kept at a version its data no longer says, or refused in
    /// words that don't say the kind changed under it.)
    #[test]
    fn a_pin_of_an_older_kind_is_made_again_with_todays_or_says_both_versions() {
        let (eng, dir) = test_engine();
        let b1 = site(&eng, &dir.join("work"));
        assert!(set(&eng, &b1, Some("progress"), None, Some(json!({ "steps": [{ "text": "Build" }] }))).ok);
        let mut older = kept(&eng);
        older.kind_version = Some(0);
        eng.db.save_pin(&older).unwrap();
        let version = olo_armada_proto::pin_kinds::kind("progress").unwrap().version();
        let refused = ask(&eng, &b1, Request::PinData { tree_id: "site".into(), name: "work".into(), data: json!({ "steps": [{ "txt": "Build" }] }), merge: false, look: false });
        let why = refused.error.unwrap_or_default();
        assert!(why.contains(&format!("version {version}")) && why.contains("version 0") && why.contains("steps[0]"), "{why}");
        assert!(ask(&eng, &b1, Request::PinData { tree_id: "site".into(), name: "work".into(), data: json!({ "steps": [{ "text": "Build", "state": "done" }] }), merge: false, look: false }).ok);
        assert_eq!(kept(&eng).kind_version, Some(version));
    }

    /// A source's run on a kind's pin goes `oa pin data`'s road: a pin made with an older
    /// version of its kind, its source printing the same data, is made again with today's;
    /// a run that prints data without the kind's shape is the run's failure, naming the
    /// key, told its owner once, the pin keeping its data and its view. (Faults: a pin left
    /// at a version its data no longer says; a source's output set as the data of a kind's
    /// pin whose view it doesn't make; a bad run's data kept.)
    #[test]
    fn a_sources_run_goes_its_kinds_road() {
        let (eng, dir) = test_engine();
        let work = dir.join("work");
        let b1 = site(&eng, &work);
        eng.hold_clock();
        assert!(set(&eng, &b1, Some("tracker"), None, Some(tracker())).ok);
        let today = olo_armada_proto::pin_kinds::kind("tracker").unwrap().version();
        let mut older = kept(&eng);
        older.kind_version = Some(0);
        eng.db.save_pin(&older).unwrap();
        std::fs::write(work.join("good.json"), tracker().to_string()).unwrap();
        std::fs::write(work.join("bad.json"), r#"{"groups":[{"title":"API","items":[{"state":"done"}]}]}"#).unwrap();
        let prints = "if [ -f bad ]; then cat bad.json; else cat good.json; fi";
        let source = SourceAsk::Set { command: vec!["sh".into(), "-c".into(), prints.into()], cwd: None, every_secs: 2, merge: false, always: false };
        assert!(ask(&eng, &b1, Request::PinSource { tree_id: "site".into(), name: "work".into(), ask: source }).ok);
        let sam = UserIdentity { handle: "sam".into(), email: String::new(), display_name: "sam".into(), auth_level: AuthLevel::LocalPeer { uid: 0 } };
        let mut sams = Present::open(&eng, &sam, None, None);
        sams.says(at("site", PlaceTab::Pins, None));
        let until = Instant::now() + Duration::from_secs(20);
        while kept(&eng).kind_version != Some(today) {
            assert!(Instant::now() < until, "its same data never made it today's version");
            std::thread::sleep(Duration::from_millis(20));
        }
        let before = kept(&eng);
        assert_eq!((&before.data, &before.view), (&tracker(), &olo_armada_proto::pin_kinds::kind("tracker").unwrap().expand(&tracker()).unwrap()));

        std::fs::write(work.join("bad"), "").unwrap();
        eng.turn_clock(4_000);
        let failed = loop {
            if let Some(why) = kept(&eng).source_state.and_then(|s| s.failed) {
                break why;
            }
            assert!(Instant::now() < until, "its run never failed");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(failed.contains("groups[0].items[0]: needs “text”"), "{failed}");
        let after = kept(&eng);
        assert_eq!((&after.data, &after.view), (&before.data, &before.view));
        // (Its owner told after the failure is kept: waited for, then once.)
        let told = || eng.db.list_undelivered_inbox("site", "b-1").unwrap().into_iter().filter(|i| i.kind == olo_armada_proto::InboxKind::PinSourceFailed).count();
        while told() == 0 {
            assert!(Instant::now() < until, "its owner was never told");
            std::thread::sleep(Duration::from_millis(20));
        }
        // (As `oa pin list` says it: a run that changes nothing saves nothing.)
        let last_run = || match ask(&eng, &b1, Request::PinList { tree_id: "site".into() }).data {
            Some(olo_armada_proto::ResponseData::Pins(pins)) => pins.into_iter().find(|p| p.name == "work").and_then(|p| p.source_state).and_then(|s| s.last_run_at),
            _ => None,
        };
        let ran = last_run();
        eng.turn_clock(4_000);
        let again = Instant::now() + Duration::from_secs(20);
        while last_run() == ran {
            assert!(Instant::now() < again, "it never ran again");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(told(), 1, "its owner told more than once");
        sams.close();
    }
}
