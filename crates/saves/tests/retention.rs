use oot_saves::{
    prune_backups, restore, run_after_verified_backup, BackupLimits, RetentionError,
    RetentionPolicy, SaveRootLock, DEFAULT_KEEP_NEWEST,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

static NEXT: AtomicU64 = AtomicU64::new(0);
const HOUR: u64 = 3600;

struct Tree(PathBuf);
impl Tree {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "oot-saves-retention-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        for dir in ["saves", "state", "backups"] {
            fs::create_dir_all(path.join(dir)).unwrap();
        }
        fs::write(
            path.join("saves").join("slot.bin"),
            b"authored fake save\0v1",
        )
        .unwrap();
        Self(path)
    }
    fn saves(&self) -> PathBuf {
        self.0.join("saves")
    }
    fn backups(&self) -> PathBuf {
        self.0.join("backups")
    }
    fn lock(&self) -> SaveRootLock {
        SaveRootLock::acquire(self.0.join("state").join("save.lock"), self.saves()).unwrap()
    }
    /// A real verified backup child, renamed so its embedded time is `secs`.
    fn child(&self, secs: u64) -> PathBuf {
        let made = run_after_verified_backup(
            &self.saves(),
            &self.backups(),
            &BackupLimits::default(),
            || Ok::<_, ()>(()),
        )
        .unwrap();
        let named = self.backups().join(update_name(secs));
        fs::rename(made.backup_root, &named).unwrap();
        named
    }
}
impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn nanos(secs: u64) -> u128 {
    u128::from(secs) * 1_000_000_000
}
fn update_name(secs: u64) -> String {
    format!("update-1-{:x}-0", nanos(secs))
}
fn staging_name(secs: u64) -> String {
    format!("staging-1-{:x}-0", nanos(secs))
}
fn at(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}
fn prune(
    tree: &Tree,
    protected: &[PathBuf],
    now: u64,
) -> Result<oot_saves::RetentionReport, RetentionError> {
    prune_backups(
        &tree.lock(),
        &tree.backups(),
        None,
        protected,
        &RetentionPolicy::default(),
        &BackupLimits::default(),
        at(now),
    )
}
fn names(dir: &Path) -> Vec<String> {
    let mut all: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    all.sort();
    all
}

#[test]
fn keeps_only_the_five_newest_verified_backups() {
    let tree = Tree::new();
    let all: Vec<PathBuf> = (1..=8).map(|n| tree.child(n * 10)).collect();
    let report = prune(&tree, &[], 1000).unwrap();
    assert_eq!(DEFAULT_KEEP_NEWEST, 5);
    for old in &all[..3] {
        assert!(!old.exists(), "{} should be pruned", old.display());
    }
    for new in &all[3..] {
        assert!(new.exists(), "{} should be kept", new.display());
    }
    assert_eq!(report.removed_backups.len(), 3);
    assert_eq!(report.kept.len(), 5);
    let dest = tree.0.join("restored");
    fs::create_dir(&dest).unwrap();
    restore(&all[7], &dest, &BackupLimits::default()).unwrap();
    assert_eq!(
        fs::read(dest.join("slot.bin")).unwrap(),
        b"authored fake save\0v1"
    );
}

#[test]
fn fewer_than_the_bound_removes_nothing_and_a_second_pass_is_a_no_op() {
    let tree = Tree::new();
    for n in 1..=4 {
        tree.child(n * 10);
    }
    assert!(prune(&tree, &[], 1000).unwrap().removed_backups.is_empty());
    for n in 5..=7 {
        tree.child(n * 10);
    }
    assert_eq!(prune(&tree, &[], 1000).unwrap().removed_backups.len(), 2);
    let again = prune(&tree, &[], 1000).unwrap();
    assert!(again.removed_backups.is_empty() && again.removed_orphans.is_empty());
    assert_eq!(names(&tree.backups()).len(), 5);
}

#[test]
fn backups_referenced_by_an_open_conflict_survive_in_addition_to_the_five() {
    let tree = Tree::new();
    let all: Vec<PathBuf> = (1..=9).map(|n| tree.child(n * 10)).collect();
    let protected = vec![all[0].clone(), all[2].clone()];
    let report = prune(&tree, &protected, 1000).unwrap();
    assert!(all[0].exists() && all[2].exists());
    assert!(!all[1].exists());
    assert!(!all[3].exists());
    assert!(all[4..].iter().all(|p| p.exists()));
    assert_eq!(report.kept.len(), 7);
    assert_eq!(report.removed_backups.len(), 2);
}

#[test]
fn old_children_without_a_receipt_are_orphans_young_ones_are_left() {
    let tree = Tree::new();
    let old = tree.backups().join(update_name(100));
    let young = tree.backups().join(update_name(100 + 20 * HOUR));
    for dir in [&old, &young] {
        fs::create_dir(dir).unwrap();
        fs::write(dir.join("half-written"), b"x").unwrap();
    }
    let report = prune(&tree, &[], 100 + 25 * HOUR).unwrap();
    assert!(!old.exists());
    assert!(young.exists());
    assert_eq!(report.removed_orphans, vec![old]);
}

#[test]
fn unverified_children_never_count_toward_the_kept_five() {
    let tree = Tree::new();
    let broken = tree.backups().join(update_name(900));
    fs::create_dir(&broken).unwrap();
    let good: Vec<PathBuf> = (1..=5).map(|n| tree.child(n * 10)).collect();
    prune(&tree, &[], 1000).unwrap();
    assert!(good.iter().all(|p| p.exists()));
    assert!(broken.exists(), "within the age bound, so left alone");
}

#[test]
fn stale_staging_is_removed_inside_kept_children_and_at_the_root() {
    let tree = Tree::new();
    let kept = tree.child(10);
    let stale_inner = kept.join(staging_name(5));
    let fresh_inner = kept.join(staging_name(100 + 24 * HOUR));
    let stale_top = tree.backups().join(staging_name(5));
    for dir in [&stale_inner, &fresh_inner, &stale_top] {
        fs::create_dir(dir).unwrap();
        fs::write(dir.join("partial"), b"x").unwrap();
    }
    prune(&tree, &[], 100 + 25 * HOUR).unwrap();
    assert!(kept.exists());
    assert!(!stale_inner.exists());
    assert!(fresh_inner.exists());
    assert!(!stale_top.exists());
}

#[test]
fn entries_that_are_not_ours_are_never_touched() {
    let tree = Tree::new();
    fs::write(tree.backups().join("notes.txt"), b"mine").unwrap();
    fs::create_dir(tree.backups().join("keepme")).unwrap();
    fs::create_dir(tree.backups().join("update-not-a-backup")).unwrap();
    fs::create_dir(tree.backups().join("staging-oops")).unwrap();
    for n in 1..=7 {
        tree.child(n * 10);
    }
    prune(&tree, &[], 100_000_000).unwrap();
    let left = names(&tree.backups());
    for name in ["notes.txt", "keepme", "update-not-a-backup", "staging-oops"] {
        assert!(left.contains(&name.to_owned()), "{name} was touched");
    }
    assert_eq!(left.len(), 4 + 5);
}

#[test]
fn works_on_children_made_by_the_real_gate() {
    let tree = Tree::new();
    for _ in 0..7 {
        run_after_verified_backup(
            &tree.saves(),
            &tree.backups(),
            &BackupLimits::default(),
            || Ok::<_, ()>(()),
        )
        .unwrap();
    }
    let report = prune_backups(
        &tree.lock(),
        &tree.backups(),
        None,
        &[],
        &RetentionPolicy::default(),
        &BackupLimits::default(),
        SystemTime::now(),
    )
    .unwrap();
    assert_eq!(report.removed_backups.len(), 2);
    assert_eq!(names(&tree.backups()).len(), 5);
}

#[test]
fn rejects_a_zero_bound_and_unsafe_roots() {
    let tree = Tree::new();
    tree.child(10);
    let lock = tree.lock();
    let limits = BackupLimits::default();
    let zero = RetentionPolicy {
        keep_newest: 0,
        ..RetentionPolicy::default()
    };
    let go = |root: &Path, policy: &RetentionPolicy| {
        prune_backups(&lock, root, None, &[], policy, &limits, at(1000))
    };
    assert!(matches!(
        go(&tree.backups(), &zero),
        Err(RetentionError::InvalidPolicy(_))
    ));
    let policy = RetentionPolicy::default();
    assert!(go(Path::new("relative-backups"), &policy).is_err());
    assert!(go(&tree.saves(), &policy).is_err());
    assert!(go(&tree.saves().join("nested"), &policy).is_err());
    assert!(go(&tree.0, &policy).is_err());
    assert_eq!(names(&tree.backups()).len(), 1);
    assert_eq!(names(&tree.saves()), vec!["slot.bin".to_owned()]);
}

#[cfg(unix)]
#[test]
fn symlinked_entries_are_never_followed_or_removed() {
    use std::os::unix::fs::symlink;
    let tree = Tree::new();
    let outside = tree.0.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("precious"), b"x").unwrap();
    let link = tree.backups().join(update_name(1));
    symlink(&outside, &link).unwrap();
    let stale = tree.backups().join(staging_name(1));
    symlink(&outside, &stale).unwrap();
    prune(&tree, &[], 100 * HOUR).unwrap();
    assert!(outside.join("precious").exists());
    assert!(fs::symlink_metadata(&link).is_ok());
    assert!(fs::symlink_metadata(&stale).is_ok());
}

fn prune_with(
    tree: &Tree,
    just_created: Option<&Path>,
    protected: &[PathBuf],
    now: u64,
) -> Result<oot_saves::RetentionReport, RetentionError> {
    prune_backups(
        &tree.lock(),
        &tree.backups(),
        just_created,
        protected,
        &RetentionPolicy::default(),
        &BackupLimits::default(),
        at(now),
    )
}

#[test]
fn a_backup_stamped_before_its_elders_by_a_clock_reset_is_still_kept() {
    for pass in [true, false] {
        let tree = Tree::new();
        let elders: Vec<PathBuf> = (0..5).map(|n| tree.child(1000 + n)).collect();
        // The clock went backwards: the fresh child carries the oldest stamp.
        let fresh = tree.child(10);
        let report = prune_with(&tree, pass.then_some(fresh.as_path()), &[], 2000).unwrap();
        assert_eq!(
            fresh.exists(),
            pass,
            "without the hint the fresh child sorts oldest and is removed"
        );
        if pass {
            assert_eq!(report.kept.len(), 5);
            assert_eq!(report.kept[0], fresh);
            assert!(!elders[0].exists(), "the oldest elder gives up its place");
            assert!(elders[1..].iter().all(|p| p.exists()));
        }
    }
}

#[test]
fn backups_stamped_in_the_future_by_a_reset_clock_do_not_crowd_out_later_real_ones() {
    let tree = Tree::new();
    // Elders were stamped by a clock that ran ahead; real time is now far behind.
    let elders: Vec<PathBuf> = (0..5).map(|n| tree.child(1000 + n)).collect();
    let mut real = Vec::new();
    for (n, now) in [(10, 11), (20, 21), (30, 31)] {
        let fresh = tree.child(n);
        prune_with(&tree, Some(&fresh), &[], now).unwrap();
        real.push(fresh);
        assert!(
            real.iter().all(|p| p.exists()),
            "every real backup made since the reset survives later passes"
        );
    }
    let survivors = elders.iter().filter(|p| p.exists()).count();
    assert_eq!(survivors, 2, "only the leftover slots go to future stamps");
    assert!(elders[3].exists() && elders[4].exists());
}

#[test]
fn a_small_backward_clock_step_does_not_demote_the_latest_earlier_backup() {
    let tree = Tree::new();
    let old: Vec<PathBuf> = (0..5).map(|n| tree.child(1000 + n * 100)).collect();
    // Stamped by a clock 30 s fast, then the clock stepped back 30 s.
    let ahead = tree.child(1530);
    prune_with(&tree, Some(&ahead), &[], 1530).unwrap();
    let after = tree.child(1520);
    prune_with(&tree, Some(&after), &[], 1520).unwrap();
    assert!(after.exists());
    assert!(ahead.exists(), "a 30 s skew is not a future stamp");
    assert!(old[4].exists() && old[3].exists() && old[2].exists());
    assert!(!old[0].exists() && !old[1].exists());
}

#[test]
fn protected_paths_must_be_direct_children_of_the_root_as_given() {
    let tree = Tree::new();
    let all: Vec<PathBuf> = (1..=7).map(|n| tree.child(n * 10)).collect();
    let before = names(&tree.backups());
    let name = all[0].file_name().unwrap();
    let elsewhere = tree.0.join("elsewhere").join(name);
    let relative = PathBuf::from(name);
    for bad in [elsewhere, relative, tree.backups()] {
        assert!(matches!(
            prune_with(&tree, None, std::slice::from_ref(&bad), 1000),
            Err(RetentionError::NotAChild(_))
        ));
        assert!(matches!(
            prune_with(&tree, Some(&bad), &[], 1000),
            Err(RetentionError::NotAChild(_))
        ));
    }
    assert_eq!(names(&tree.backups()), before, "nothing removed on refusal");
}

#[cfg(unix)]
#[test]
fn a_protected_path_spelled_through_a_symlinked_ancestor_is_refused_not_ignored() {
    use std::os::unix::fs::symlink;
    let tree = Tree::new();
    let all: Vec<PathBuf> = (1..=7).map(|n| tree.child(n * 10)).collect();
    let link = tree.0.join("link");
    symlink(&tree.0, &link).unwrap();
    let via_link = link.join("backups");
    let result = prune_backups(
        &tree.lock(),
        &via_link,
        None,
        &[all[0].clone()],
        &RetentionPolicy::default(),
        &BackupLimits::default(),
        at(1000),
    );
    assert!(matches!(result, Err(RetentionError::NotAChild(_))));
    assert!(all.iter().all(|p| p.exists()));
}

#[test]
fn children_whose_receipt_cannot_be_checked_are_kept_and_reported() {
    let tree = Tree::new();
    let all: Vec<PathBuf> = (1..=7).map(|n| tree.child(n * 10)).collect();
    let tight = BackupLimits {
        max_entries: 0,
        ..BackupLimits::default()
    };
    let report = prune_backups(
        &tree.lock(),
        &tree.backups(),
        None,
        &[],
        &RetentionPolicy::default(),
        &tight,
        at(100 * HOUR),
    )
    .unwrap();
    assert!(all.iter().all(|p| p.exists()), "a real backup was removed");
    assert_eq!(report.unverifiable.len(), 7);
    assert!(report.removed_backups.is_empty() && report.removed_orphans.is_empty());
}

#[test]
fn an_unreadable_receipt_is_kept_but_a_missing_one_is_an_orphan() {
    let tree = Tree::new();
    let damaged = tree.child(10);
    fs::write(damaged.join("receipt"), b"garbage").unwrap();
    let empty = tree.backups().join(update_name(20));
    fs::create_dir(&empty).unwrap();
    let report = prune(&tree, &[], 100 * HOUR).unwrap();
    assert!(damaged.exists());
    assert!(!empty.exists());
    assert_eq!(report.unverifiable, vec![damaged]);
}

#[test]
fn one_pass_examines_a_bounded_number_of_entries() {
    let tree = Tree::new();
    let total = oot_saves::MAX_SCAN_ENTRIES + 100;
    for n in 0..total {
        fs::create_dir(tree.backups().join(update_name(n as u64 + 1))).unwrap();
    }
    let mut passes = 0;
    let mut removed = 0;
    loop {
        let report = prune(&tree, &[], 100 * HOUR).unwrap();
        assert!(report.removed_orphans.len() <= oot_saves::MAX_SCAN_ENTRIES);
        removed += report.removed_orphans.len();
        passes += 1;
        if !report.truncated {
            break;
        }
        assert!(passes < 10);
    }
    assert!(passes >= 2, "the first pass must stop at the bound");
    assert_eq!(removed, total);
    assert!(names(&tree.backups()).is_empty());
}
