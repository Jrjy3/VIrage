"""The game's process tree and the injector that follows it, on real processes."""

import subprocess
import sys
import time

from virage import record
from virage import tree as tree_module
from virage.tree import ProcessTree, creation_time

# A parent that starts a child and ends at once: the child outlives it, as an engine that
# starts itself again does.
ORPHAN = (
    "import subprocess, sys; "
    "c = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)']); "
    "print(c.pid, flush=True)"
)


def test_a_child_that_outlives_its_parent_stays_in_the_tree():
    parent = subprocess.Popen([sys.executable, "-c", ORPHAN], stdout=subprocess.PIPE, text=True)
    other = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
    tree = ProcessTree(parent.pid)
    try:
        child = int(parent.stdout.readline())
        tree.refresh()
        parent.wait(timeout=10)
        tree.refresh()
        pids = tree.pids()
        assert parent.pid in pids and child in pids
        # A process the tree did not start is not the game's.
        assert other.pid not in pids
        assert child in {m["pid"] for m in tree.live()}
        assert child in tree.terminate_rest()
        assert creation_time(child) is None
        assert all(member["ended"] for member in tree.describe())
    finally:
        other.kill()
        other.wait()


def test_without_a_job_the_tree_follows_parent_ids(monkeypatch):
    """Windows refused the job object. No real process is touched."""
    created = {10: 100, 11: 110, 12: 90, 13: 130}
    listed = [(10, 1), (11, 10), (12, 10), (20, 1)]
    monkeypatch.setattr(tree_module, "job_for", lambda pid: None)
    monkeypatch.setattr(tree_module, "creation_time", created.get)
    monkeypatch.setattr(tree_module, "processes", lambda: listed)
    monkeypatch.setattr(tree_module, "now_filetime", lambda: 120)
    tree = ProcessTree(10)
    tree.refresh()
    # 12 is older than 10: its parent was an earlier process with the same id.
    assert tree.pids() == {10, 11}
    # 11 is gone; 13 was created after that, by an unrelated process that got its id.
    listed[:] = [(10, 1)]
    tree.refresh()
    listed[:] = [(10, 1), (13, 11)]
    tree.refresh()
    assert tree.pids() == {10, 11}


class FakeTree:
    def __init__(self):
        self.members = [{"pid": 1, "created": 10}]

    def refresh(self):
        pass

    def live(self):
        return list(self.members)


def watch(tree, folder):
    return record.Injector(tree, folder / "virage.dll", None, folder / "loaded.txt")


def test_the_injector_follows_a_restarted_engine(monkeypatch, tmp_path):
    tree = FakeTree()
    calls = []
    monkeypatch.setattr(record, "title_code_running", lambda pid, identity: pid != 1)
    monkeypatch.setattr(record, "module_loaded", lambda pid, name: False)
    monkeypatch.setattr(record, "inject", lambda pid, dll: calls.append(pid))
    injector = watch(tree, tmp_path)
    injector.start()
    try:
        tree.members.append({"pid": 2, "created": 11})
        deadline = time.monotonic() + 5
        while calls != [2] and time.monotonic() < deadline:
            time.sleep(0.01)
        # The engine starts again in a new process; the first one ends.
        tree.members[1:] = [{"pid": 3, "created": 12}]
        while calls != [2, 3] and time.monotonic() < deadline:
            time.sleep(0.01)
    finally:
        injector.stop()
    assert calls == [2, 3]
    assert [t["pid"] for t in injector.targets] == [2, 3]
    assert injector.outcome() == "injected"


def test_the_injector_leaves_a_process_that_loaded_the_dll(monkeypatch, tmp_path):
    tree = FakeTree()
    calls = []
    monkeypatch.setattr(record, "title_code_running", lambda pid, identity: True)
    monkeypatch.setattr(record, "module_loaded", lambda pid, name: True)
    monkeypatch.setattr(record, "inject", lambda pid, dll: calls.append(pid))
    injector = watch(tree, tmp_path)
    injector.start()
    deadline = time.monotonic() + 5
    while not injector.targets and time.monotonic() < deadline:
        time.sleep(0.01)
    injector.stop()
    assert calls == [] and injector.outcome() == "port"
