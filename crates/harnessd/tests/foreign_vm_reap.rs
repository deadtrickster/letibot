//! The reaper's firecode half reads one store and acts on the whole box, so a daemon or a test on a
//! store of its own must leave every other store's VMs alone.

use letibot_testenv::{EnvGuard, TempDir};
use letibot_tokencore::store::{OwnerKind, OwnerRow, OwnerState, Store};

/// A firecode with four sessions on the box. `state reap` does what the real one does: an owner not
/// on stdin has its VM stopped unless `--no-stop` is given, and its state released.
const FIRECODE: &str = r#"#!/bin/sh
ROOT='@ROOT@'
case "$1 $2" in
"state ls")
  echo '{"sessions":[{"name":"a","owner":"letibot:s-elsewhere:1"},{"name":"b","owner":"letibot:s-live:1"},{"name":"c","owner":"letibot:s-closed:1"},{"name":"d","owner":"letibot:s-closing:1"}]}' ;;
"state reap")
  cat > "$ROOT/alive"
  for id in s-elsewhere s-live s-closed s-closing; do
    grep -q "$id" "$ROOT/alive" && continue
    case "$*" in *--no-stop*) ;; *) echo "$id" >> "$ROOT/stopped" ;; esac
    echo "$id" >> "$ROOT/released"
  done
  echo '{"dry_run":false,"reaped":[],"kept":[],"kept_unextracted":0}' ;;
"pool sleep") echo '{"slept":[]}' ;;
*) echo '{}' ;;
esac
"#;

#[test]
fn a_pass_stops_no_vm_and_releases_only_owners_its_own_store_closed() {
    use std::os::unix::fs::PermissionsExt;
    letibot_testenv::isolate();
    let root = TempDir::new("foreign-vm-reap");
    let bin = root.path().join("firecode");
    std::fs::write(
        &bin,
        FIRECODE.replace("@ROOT@", &root.path().display().to_string()),
    )
    .expect("the stub");
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("its mode");
    let mut env = EnvGuard::lock();
    env.set("FIRECODE_BIN", &bin);

    let store = Store::open(&root.path().join("sessions.db")).expect("a store");
    let now = letibot_metrics::now_ms() as i64;
    for (id, state) in [
        ("s-live", OwnerState::Live),
        ("s-closing", OwnerState::Closing),
        ("s-closed", OwnerState::Closed),
    ] {
        let mut row = OwnerRow::live(id, OwnerKind::Session, Some("/tmp".into()), now);
        row.state = state;
        store.put_owner(&row).expect("the owner row");
    }

    let said = letibot_harnessd::reap_pass::pass(&store, None, "test");
    let read = |f: &str| std::fs::read_to_string(root.path().join(f)).unwrap_or_default();
    assert_eq!(read("stopped"), "", "the pass stopped a VM: {said:?}");
    assert_eq!(
        read("released").trim(),
        "s-closed",
        "only the owner this store closed is released: {said:?}"
    );
}
