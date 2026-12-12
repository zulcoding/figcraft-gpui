#!/usr/bin/env python3
"""One-off restore test for snapshot figcraft-gpui-mvp-1 (ihalotec workspace).

Creates a throwaway machine from the snapshot, verifies the MVP + toolchain
are actually on the restored disk, then deletes the machine. The machine is
also created with deleteAfterSeconds=900 so InstaBox removes it by itself if
this script dies before the explicit delete.
"""
import importlib.util
import json
import sys
import time
import uuid

spec = importlib.util.spec_from_file_location(
    "instabox_helper",
    "/home/hatch/workspace/custom-connectors/custom.instabox/bin/instabox.py",
)
helper = importlib.util.module_from_spec(spec)
spec.loader.exec_module(helper)
call = helper.call

SNAPSHOT_ID = "sn_agrgiyxtvka2mppssyae2uojki"
NAME = "figcraft-restore-test"


def fail(msg):
    print(json.dumps({"ok": False, "error": msg}, indent=2))
    sys.exit(1)


# 1. Snapshot must still be ready.
status, snap = call("GET", f"/v1/snapshots/{SNAPSHOT_ID}")
print("snapshot-get:", status, json.dumps(snap)[:400])
if status >= 400 or snap.get("status") != "ready":
    fail(f"snapshot not ready: {snap}")

# 2. Create the test machine from the snapshot.
payload = {"name": NAME, "snapshotId": SNAPSHOT_ID, "deleteAfterSeconds": 900}
status, created = call("POST", "/v1/machines", payload,
                       {"Idempotency-Key": str(uuid.uuid4())})
print("create:", status, json.dumps(created)[:600])
if status == 400 and "deleteAfterSeconds" in json.dumps(created):
    payload = {"name": NAME, "snapshotId": SNAPSHOT_ID}
    status, created = call("POST", "/v1/machines", payload,
                           {"Idempotency-Key": str(uuid.uuid4())})
    print("create retry (no deleteAfterSeconds):", status, json.dumps(created)[:600])
if status >= 400:
    fail(f"create failed: {created}")
machine_id = created.get("id") or created.get("machineId") or created.get("machine", {}).get("id")
if not machine_id:
    fail(f"no machine id in create response: {created}")
print("machine id:", machine_id)

# 3. Poll until running and ready.
ready = False
for _ in range(24):
    time.sleep(15)
    status, m = call("GET", f"/v1/machines/{machine_id}")
    state = m.get("state") or m.get("status")
    runtime = m.get("runtimeReady", m.get("runtime", {}).get("ready"))
    print("poll:", status, "state=", state, "runtimeReady=", runtime)
    if state == "running" and runtime is True:
        ready = True
        break
    if state in ("error", "failed"):
        fail(f"machine entered bad state: {m}")
if not ready:
    fail("machine did not become running+ready in time")

# 4. Verify the restored disk.
checks = (
    "echo '--- tree ---'; ls /data/workspace/figcraft-gpui/ 2>&1 | head -20; "
    "echo '--- crates ---'; ls /data/workspace/figcraft-gpui/crates/ 2>&1; "
    "echo '--- rust ---'; export PATH=\"$HOME/.cargo/bin:$PATH\"; "
    "cargo --version 2>&1; rustc --version 2>&1; "
    "echo '--- libs ---'; ldconfig -p 2>/dev/null | grep -E 'libxkbcommon-x11|libvulkan' | head -5; "
    "ls /usr/lib/x86_64-linux-gnu/libxkbcommon-x11* 2>&1; "
    "echo '--- binary ---'; ls -la /data/workspace/figcraft-gpui/target/debug/figcraft-gpui 2>&1; "
    "echo '--- snapshot marker ---'; ls /data/workspace/figcraft-gpui/*.md 2>&1 | head"
)
status, out = call("POST", f"/v1/machines/{machine_id}/exec",
                   {"cmd": checks, "timeoutSeconds": 120})
print("exec:", status)
print(json.dumps(out, indent=2)[:4000])

# 5. Delete the test machine (explicit; auto-delete is only a backstop).
status, deleted = call("DELETE", f"/v1/machines/{machine_id}", None,
                       {"X-Confirm-Delete": machine_id,
                        "Idempotency-Key": str(uuid.uuid4())})
print("delete:", status, json.dumps(deleted)[:400])

print(json.dumps({"ok": True, "machine_id": machine_id,
                  "exec_status": status}, indent=2))
