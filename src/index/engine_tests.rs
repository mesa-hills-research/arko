//! Tests that reach the engine's private state, to hold a call at a chosen
//! point while another session acts.

use super::*;

/// Creating an index again (to change its settings) keeps what another
/// session saved in its manifest while the creation waited, such as the
/// tokens and dollars an embedding run spent.
#[test]
fn create_keeps_what_another_session_saved_while_it_waited() {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("proj");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "pub fn example() {}\n").unwrap();
    let data = temp.path().join("data");
    let open =
        || Indexes::open_with(&data, &root, Backend::Hash, false, Timing::default(), None).unwrap();
    let first = open();
    let args = CreateArgs {
        path: root.clone(),
        cwd: root.clone(),
        kind: Some(Kind::Code),
        name: Some("proj".into()),
        include: Vec::new(),
        exclude: Vec::new(),
        monitor: false,
        embed: Some(false),
        max_embed_tokens: None,
        lifetime: Some(Lifetime::Keep),
        created_by_session: None,
        created_by_run: None,
        wait: false,
        defer_embed: false,
    };
    let outcome = first.create_blocking(&args).unwrap();
    let second = open();

    // The second creation waits to stop the index's watcher, after it read
    // the manifest, while this test holds the watcher's lock.
    let entry = first.entry(&outcome.layout);
    let watcher = lock(&entry.watcher);
    // SAFETY: a plain system call, whose descriptor `OwnedFd` closes.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    assert!(fd >= 0);
    // SAFETY: `fd` is a new descriptor that nothing else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let file = outcome.layout.dir.join(store::MANIFEST_FILE);
    let file = CString::new(file.as_os_str().as_bytes()).unwrap();
    // SAFETY: `file` is a valid C string for the call's length.
    let watched =
        unsafe { libc::inotify_add_watch(fd.as_raw_fd(), file.as_ptr(), libc::IN_CLOSE_NOWRITE) };
    assert!(watched >= 0);
    let creator = {
        let (first, args) = (first.clone(), args.clone());
        std::thread::spawn(move || first.create_blocking(&args).unwrap())
    };
    let until = Instant::now() + Duration::from_secs(5);
    let mut events = [0u8; 1024];
    loop {
        // SAFETY: `events` is writable for its whole length.
        let read = unsafe { libc::read(fd.as_raw_fd(), events.as_mut_ptr().cast(), events.len()) };
        if read > 0 {
            break;
        }
        assert!(
            Instant::now() < until,
            "the creation didn't read the manifest"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    second
        .update_manifest(&outcome.layout, |manifest| {
            manifest.embed_tokens += 123;
            manifest.embed_cost += 0.25;
        })
        .unwrap();
    drop(watcher);
    creator.join().unwrap();
    let saved = store::load_manifest(&outcome.layout.dir).unwrap();
    runtime.block_on(first.shutdown());
    runtime.block_on(second.shutdown());
    assert_eq!(
        saved.embed_tokens, 123,
        "the creation undid the other session's spending"
    );
    assert_eq!(saved.embed_cost, 0.25);
}

/// Concurrent status reads, `known`, `summary`, `touch_last_search`, and
/// `sweep_once` across multiple threads make forward progress without deadlock.
#[test]
fn concurrent_status_search_touch_and_sweep_all_finish() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("proj");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "pub fn example() {}\n").unwrap();
    let data = temp.path().join("data");
    let indexes =
        Indexes::open_with(&data, &root, Backend::Hash, false, Timing::default(), None).unwrap();
    let args = CreateArgs {
        path: root.clone(),
        cwd: root.clone(),
        kind: Some(Kind::Code),
        name: Some("proj".into()),
        include: Vec::new(),
        exclude: Vec::new(),
        monitor: false,
        embed: Some(false),
        max_embed_tokens: None,
        lifetime: Some(Lifetime::Keep),
        created_by_session: None,
        created_by_run: None,
        wait: false,
        defer_embed: false,
    };
    let outcome = indexes.create_blocking(&args).unwrap();
    let done = Arc::new(AtomicU64::new(0));
    let mut threads = Vec::new();
    for worker in 0..4u64 {
        let indexes = Arc::clone(&indexes);
        let root = root.clone();
        let layout = outcome.layout.clone();
        let done = Arc::clone(&done);
        threads.push(std::thread::spawn(move || {
            for i in 0..100u64 {
                match (worker + i) % 4 {
                    0 => {
                        let _ = indexes.status_for(StatusScope::Visible { session: None }, &root);
                    }
                    1 => {
                        let _ = indexes.known(&root);
                        let _ = indexes.summary();
                    }
                    2 => {
                        indexes.touch_last_search(&layout);
                    }
                    _ => {
                        let _ = indexes.sweep_once();
                    }
                }
            }
            done.fetch_add(1, Ordering::SeqCst);
        }));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while done.load(Ordering::SeqCst) < 4 {
        assert!(
            Instant::now() < deadline,
            "concurrent index operations stalled"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    for thread in threads {
        thread.join().unwrap();
    }
    runtime.block_on(indexes.shutdown());
}

/// `index_create` stopped while it waits for another build of the index
/// changes nothing: it doesn't rename the index, and no build runs once the
/// other one ends.
#[test]
fn a_creation_stopped_while_it_waits_for_the_build_lock_changes_nothing() {
    use arko_agents::TaskContext;
    use arko_agents::stop::StopSource;

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("proj");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "pub fn first() {}\n").unwrap();
    let indexes = Indexes::open_with(
        &temp.path().join("data"),
        &root,
        Backend::Hash,
        false,
        Timing::default(),
        None,
    )
    .unwrap();
    let first = indexes
        .create_blocking(&CreateArgs {
            path: root.clone(),
            cwd: root.clone(),
            kind: Some(Kind::Code),
            name: Some("first".into()),
            include: Vec::new(),
            exclude: Vec::new(),
            monitor: false,
            embed: Some(false),
            max_embed_tokens: None,
            lifetime: Some(Lifetime::Keep),
            created_by_session: None,
            created_by_run: None,
            wait: false,
            defer_embed: false,
        })
        .unwrap();
    assert_eq!(first.record.files, 1);
    std::fs::write(root.join("src/extra.rs"), "pub fn second() {}\n").unwrap();
    let entry = indexes.entry(&first.layout);
    // Another build holds the lock.
    let other_build = lock(&entry.build_lock);
    let create = indexes
        .tools()
        .into_iter()
        .find(|tool| tool.name() == "index_create")
        .unwrap();
    let stop = StopSource::new();
    let mut context = TaskContext::new(uuid::Uuid::new_v4(), "main", "", &root);
    context.stop = stop.signal();
    let params = serde_json::from_value(serde_json::json!({
        "name": "renamed", "path": ".", "kind": "code", "lifetime": "keep",
        "embed": false, "monitor": false
    }))
    .unwrap();
    let manifest = || store::load_manifest(&first.layout.dir).unwrap();
    runtime.block_on(async {
        let running = create.execute(&context, params);
        tokio::select! {
            answer = running => panic!("index_create ended while the lock was held: {answer:?}"),
            () = tokio::time::sleep(Duration::from_millis(200)) => {}
        }
    });
    // The call was dropped, and its stop fires as the runtime fires it.
    assert_eq!(manifest().name, "first");
    stop.stop("The run was stopped.");
    // (The call's stop reaches its build through a task of its own.)
    std::thread::sleep(Duration::from_millis(100));
    drop(other_build);
    let built = runtime.block_on(tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            if manifest().last_build.unwrap().files != 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }));
    runtime.block_on(indexes.shutdown());
    assert!(built.is_err(), "a build ran after the stop");
    assert_eq!(manifest().name, "first");
}

/// What a creation of a code index of `root` named "first" takes, lexical.
fn first_index(root: &std::path::Path) -> CreateArgs {
    CreateArgs {
        path: root.to_path_buf(),
        cwd: root.to_path_buf(),
        kind: Some(Kind::Code),
        name: Some("first".into()),
        include: Vec::new(),
        exclude: Vec::new(),
        monitor: false,
        embed: Some(false),
        max_embed_tokens: None,
        lifetime: Some(Lifetime::Keep),
        created_by_session: None,
        created_by_run: None,
        wait: false,
        defer_embed: false,
    }
}

/// A creation stopped while another creation of the same new index builds
/// leaves that one's entry, and so its build lock, in place.
#[test]
fn a_stopped_creation_keeps_another_creations_entry() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("lib.rs"), "pub fn first() {}\n").unwrap();
    let indexes = Indexes::open_with(
        &temp.path().join("data"),
        &root,
        Backend::Hash,
        false,
        Timing::default(),
        None,
    )
    .unwrap();
    let id = store::index_id(&root.canonicalize().unwrap(), Kind::Code);
    let layout = Layout::new(indexes.indexes_dir().join(id));
    // The other creation has the lock and hasn't saved a manifest yet.
    let other = indexes.entry(&layout);
    let building = lock(&other.build_lock);
    assert!(!layout.dir.exists());
    let stop = Arc::new(StopSignal::new());
    stop.stop("The call was stopped.");
    let Err(error) = indexes.create_stopping_with(&first_index(&root), Some(stop)) else {
        panic!("a stopped creation built the index");
    };
    let entry = indexes.entry(&layout);
    let same = Arc::ptr_eq(&other, &entry);
    let free = entry.build_lock.try_lock().is_ok();
    drop(building);
    runtime.block_on(indexes.shutdown());
    assert!(error.contains("The call was stopped."), "{error}");
    assert!(
        same && !free,
        "the stopped creation dropped the other's entry"
    );
}

/// A creation that turns embedding off, stopped before it builds, leaves
/// the index embedding and its embedding run going.
#[test]
fn a_stopped_creation_keeps_the_embedding_going() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("lib.rs"), "pub fn first() {}\n").unwrap();
    let indexes = Indexes::open_with(
        &temp.path().join("data"),
        &root,
        Backend::Hash,
        false,
        Timing::default(),
        None,
    )
    .unwrap();
    let first = indexes.create_blocking(&first_index(&root)).unwrap();
    indexes
        .update_manifest(&first.layout, |manifest| manifest.embed = true)
        .unwrap();
    let entry = indexes.entry(&first.layout);
    let run = Arc::new(StopSignal::new());
    lock(&entry.runs).push(run.clone());
    let building = lock(&entry.build_lock);
    let stop = Arc::new(StopSignal::new());
    stop.stop("The call was stopped.");
    let Err(error) = indexes.create_stopping_with(&first_index(&root), Some(stop)) else {
        panic!("a stopped creation built the index");
    };
    let manifest = store::load_manifest(&first.layout.dir).unwrap();
    let run_stopped = run.reason();
    drop(building);
    runtime.block_on(indexes.shutdown());
    assert!(error.contains("The call was stopped."), "{error}");
    assert!(manifest.embed);
    assert_eq!(run_stopped, None);
}

/// Opens the indexes of `root` in `data`, with no embedding model.
fn open_indexes(data: &std::path::Path, root: &std::path::Path) -> Arc<Indexes> {
    Indexes::open_with(data, root, Backend::Hash, false, Timing::default(), None).unwrap()
}

/// `index_manage` rebuilding, or turning embedding on before it embeds,
/// and `index_search` bringing the index up to date before it searches,
/// stopped while another build runs, change nothing once that one ends.
#[test]
fn a_call_stopped_while_it_waits_for_the_build_lock_changes_nothing() {
    use arko_agents::TaskContext;
    use arko_agents::stop::StopSource;

    for (tool, params) in [
        (
            "index_manage",
            serde_json::json!({"action": "rebuild", "index": "first"}),
        ),
        (
            "index_manage",
            serde_json::json!({"action": "embed", "index": "first", "wait": true}),
        ),
        (
            "index_search",
            serde_json::json!({"query": "second", "index": "first", "mode": "lexical"}),
        ),
    ] {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _entered = runtime.enter();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("lib.rs"), "pub fn first() {}\n").unwrap();
        let indexes = open_indexes(&temp.path().join("data"), &root);
        let first = indexes.create_blocking(&first_index(&root)).unwrap();
        std::fs::write(root.join("extra.rs"), "pub fn second() {}\n").unwrap();
        let entry = indexes.entry(&first.layout);
        let other_build = lock(&entry.build_lock);
        let call = indexes
            .tools()
            .into_iter()
            .find(|found| found.name() == tool)
            .unwrap();
        let stop = StopSource::new();
        let mut context = TaskContext::new(uuid::Uuid::new_v4(), "main", "", &root);
        context.stop = stop.signal();
        let manifest = || store::load_manifest(&first.layout.dir).unwrap();
        runtime.block_on(async {
            let params = serde_json::from_value(params.clone()).unwrap();
            tokio::select! {
                answer = call.execute(&context, params) => {
                    // (Embedding without a key ends at once.)
                    assert!(format!("{answer:?}").contains("embedding needs"), "{answer:?}");
                }
                () = tokio::time::sleep(Duration::from_millis(200)) => {}
            }
        });
        stop.stop("The run was stopped.");
        // (The call's stop reaches its build through a task of its own.)
        std::thread::sleep(Duration::from_millis(100));
        drop(other_build);
        let built = runtime.block_on(tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                if manifest().last_build.unwrap().files != 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }));
        let embeds = manifest().embed;
        runtime.block_on(indexes.shutdown());
        assert!(built.is_err(), "{params}: a build ran after the stop");
        assert!(!embeds, "{params}: embedding was turned on");
    }
}
