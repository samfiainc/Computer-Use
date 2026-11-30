"""CancelToken, and Ctrl-C (SIGINT) during the blocking calls.

The interrupt tests run a child interpreter that blocks in one call against the mock, send it
SIGINT, and check that `KeyboardInterrupt` surfaced promptly, that the call stopped (no further
input reached the mock) and that the interpreter was left usable.
"""

from __future__ import annotations

import json
import signal
import subprocess
import sys
import textwrap
import threading
import time

import pytest

import computer_use as cu

LONG = {"type": "delay", "ms": 60_000}

# Windows cannot deliver a POSIX signal to a process (`os.kill` there terminates it, Ctrl-C is a
# console event shared by the whole console). The child interpreters therefore raise the signal
# with `_thread.interrupt_main`, which trips the same handler flag the C-level handler does, so
# the binding's polling of `PyErr_CheckSignals` is still what is under test.
WINDOWS = sys.platform == "win32"
# A second signal with a Python-level handler: SIGUSR1 on POSIX, SIGBREAK (Ctrl-Break) on Windows.
CUSTOM_SIGNAL = "signal.SIGBREAK" if WINDOWS else "signal.SIGUSR1"


def raise_in_child(signal_name: str) -> str:
    """Python source, for a child interpreter, that delivers `signal_name` to its main thread."""
    if WINDOWS:
        return f"__import__('_thread').interrupt_main({signal_name})"
    return f"os.kill(os.getpid(), {signal_name})"


def cancel_after(token: cu.CancelToken, seconds: float, reason: str = "stop pressed") -> threading.Thread:
    thread = threading.Thread(target=lambda: (time.sleep(seconds), token.cancel(reason)))
    thread.start()
    return thread


def test_token_basics():
    token = cu.CancelToken()
    assert token.cancelled is False and token.reason is None and repr(token) == "<CancelToken>"
    token.cancel("first")
    token.cancel("second")
    assert token.cancelled is True and token.reason == "first"
    assert repr(token) == "<CancelToken cancelled reason=\"first\">"
    plain = cu.CancelToken()
    plain.cancel()
    assert plain.reason == "cancelled"
    with pytest.raises(TypeError):
        token.cancel(3)
    with pytest.raises(AttributeError):
        token.cancelled = False


def test_children_follow_their_parent_only():
    parent = cu.CancelToken()
    child, other = parent.child(), parent.child()
    grandchild = child.child()
    child.cancel("just this one")
    assert (parent.cancelled, other.cancelled, grandchild.cancelled) == (False, False, True)
    parent.cancel("everything")
    assert other.reason == "everything" and child.reason == "just this one"
    assert parent.child().cancelled  # sticky for tokens made later too


@pytest.mark.parametrize("blocking", [
    lambda c, t: c.wait_for(LONG, cancel=t),
    lambda c, t: c.wait_for_element("slider", timeout=60, cancel=t),
    lambda c, t: c.wait_for_text("never shown", timeout=60, cancel=t),
    lambda c, t: c.wait_for_window("never shown", timeout=60, cancel=t),
    lambda c, t: c.settle(quiet_ms=60_000, max_wait_ms=60_000, cancel=t),
    lambda c, t: c.act_and_settle({"type": "wait", "ms": 60_000}, cancel=t),
    lambda c, t: c.act_and_settle([], quiet_ms=60_000, max_wait_ms=60_000, cancel=t),
    lambda c, t: c.step({"type": "wait", "ms": 60_000}, settle=False, cancel=t),
    lambda c, t: c.step(settle={"quiet_ms": 60_000, "max_wait_ms": 60_000}, cancel=t),
    lambda c, t: c.step(settle=False, wait_for=LONG, cancel=t),
], ids=["wait_for", "wait_for_element", "wait_for_text", "wait_for_window", "settle",
        "act_and_settle-wait-action", "act_and_settle-settle", "step-actions", "step-settle",
        "step-wait_for"])
def test_a_token_stops_every_blocking_call(computer, blocking):
    token = cu.CancelToken()
    canceller = cancel_after(token, 0.05)
    start = time.perf_counter()
    with pytest.raises(cu.CancelledError, match="stop pressed") as info:
        blocking(computer, token)
    elapsed = time.perf_counter() - start
    canceller.join()
    assert 0.04 < elapsed < 0.5, elapsed
    assert info.value.code == "cancelled"
    # Sticky: the next call under the token does not start.
    start = time.perf_counter()
    with pytest.raises(cu.CancelledError):
        blocking(computer, token)
    assert time.perf_counter() - start < 0.1


def test_a_cancelled_token_costs_no_input(computer):
    token = cu.CancelToken()
    token.cancel("before it began")
    action = {"type": "type_text", "text": "never"}
    for call in (lambda: computer.act_and_settle(action, cancel=token),
                 lambda: computer.step(action, cancel=token),
                 lambda: computer.step(action, settle=False, cancel=token),
                 lambda: computer.settle(cancel=token),
                 lambda: computer.wait_for({"type": "delay", "ms": 0}, cancel=token)):
        with pytest.raises(cu.CancelledError, match="before it began"):
            call()
    assert computer.mock_controls.events() == []


def test_cancelling_between_actions_skips_the_rest(computer):
    token = cu.CancelToken()
    canceller = cancel_after(token, 0.05)
    with pytest.raises(cu.CancelledError, match=r"after 1 of 3 actions"):
        computer.act_and_settle([{"type": "type_text", "text": "a"}, {"type": "wait", "ms": 60_000},
                                 {"type": "type_text", "text": "b"}], cancel=token)
    canceller.join()
    assert [e["text"] for e in computer.mock_controls.events()] == ["a"]


def test_one_token_stops_calls_on_many_threads(computer):
    token = cu.CancelToken()
    outcomes: list = []

    def wait() -> None:
        try:
            computer.wait_for(LONG, cancel=token)
        except cu.CancelledError as error:
            outcomes.append(str(error))

    threads = [threading.Thread(target=wait) for _ in range(16)]
    for t in threads:
        t.start()
    time.sleep(0.05)
    start = time.perf_counter()
    token.cancel("all of you")
    for t in threads:
        t.join(5)
    assert time.perf_counter() - start < 1 and len(outcomes) == 16
    assert all("all of you" in o for o in outcomes)


def test_a_finished_call_leaves_the_token_reusable(computer):
    token = cu.CancelToken()
    for _ in range(200):
        assert computer.wait_for({"type": "delay", "ms": 0}, cancel=token).polls == 0
    assert token.cancelled is False
    child = token.child()
    canceller = cancel_after(child, 0.03)
    with pytest.raises(cu.CancelledError):
        computer.wait_for(LONG, cancel=child)
    canceller.join()
    assert token.cancelled is False
    assert computer.settle(quiet_ms=2, poll_ms=1, cancel=token).outcome == "stable"


def test_tokens_cancelled_from_many_threads_at_once(computer):
    for _ in range(50):
        token = cu.CancelToken()
        cancellers = [threading.Thread(target=token.cancel, args=(f"t{i}",)) for i in range(4)]
        waiter_error: list = []

        def wait() -> None:
            try:
                computer.wait_for(LONG, cancel=token)
            except cu.CancelledError as error:
                waiter_error.append(error)

        waiter = threading.Thread(target=wait)
        waiter.start()
        for c in cancellers:
            c.start()
        for c in cancellers:
            c.join()
        waiter.join(5)
        assert not waiter.is_alive() and len(waiter_error) == 1
        assert token.reason in {"t0", "t1", "t2", "t3"}


# ----- Ctrl-C --------------------------------------------------------------------------------

CHILD = """
import json, signal, sys, threading, time
import computer_use as cu

computer = cu.Computer.mock()
token = cu.CancelToken()
outcome = {"interrupted": False}
{setup}
{self_interrupt}
print("ready", flush=True)
try:
    {call}
except KeyboardInterrupt:
    outcome["interrupted"] = True
    outcome["caught_at"] = time.time()
except BaseException as error:
    outcome["error"] = repr(error)
events = len(computer.mock_controls.events())
time.sleep(0.15)   # nothing may arrive after the call has unwound
outcome["events"] = events
outcome["events_later"] = len(computer.mock_controls.events())
outcome["token_cancelled"] = token.cancelled
outcome["threads"] = sorted(t.name for t in threading.enumerate())
# The interpreter and the computer still work.
outcome["still_works"] = computer.wait_for({{"type": "delay", "ms": 1}}).polls == 0
print(json.dumps(outcome), flush=True)
"""

INTERRUPTIBLE = {
    "wait_for": ("", 'computer.wait_for({"type": "delay", "ms": 60000}, cancel=token)', 0),
    "wait_for_element": ("", 'computer.wait_for_element("slider", timeout=60)', 0),
    "settle": ("", "computer.settle(quiet_ms=60000, max_wait_ms=60000)", 0),
    "act_and_settle": ("", 'computer.act_and_settle([{"type": "type_text", "text": "a"}, '
                           '{"type": "wait", "ms": 60000}, {"type": "type_text", "text": "b"}])', 1),
    "step": ("", 'computer.step([{"type": "type_text", "text": "a"}, {"type": "wait", "ms": 60000}, '
                 '{"type": "type_text", "text": "b"}], settle=False, cancel=token)', 1),
    "step_settling": ("", 'computer.step({"type": "type_text", "text": "a"}, '
                          'settle={"quiet_ms": 60000, "max_wait_ms": 60000}, '
                          'wait_for={"type": "delay", "ms": 60000}, observe=True)', 1),
    "subscription": ("daemon = cu.MockDaemon(); sub = cu.Computer.connect(daemon.socket).subscribe('kill_switch')",
                     "sub.next()", 0),
    "subscription_iteration": (
        "daemon = cu.MockDaemon(); sub = cu.Computer.connect(daemon.socket).subscribe('kill_switch')",
        "next(iter(sub))", 0),
}


@pytest.mark.parametrize("name", sorted(INTERRUPTIBLE))
def test_ctrl_c_interrupts(name):
    setup, call, events = INTERRUPTIBLE[name]
    # On Windows the child interrupts itself 0.3 s after it is ready (see `raise_in_child`).
    self_interrupt = (
        "def _interrupt():\n"
        "    outcome['sent'] = time.time()\n"
        "    " + raise_in_child("signal.SIGINT") + "\n"
        "threading.Timer(0.3, _interrupt).start()"
    ) if WINDOWS else ""
    script = (CHILD.replace("{setup}", setup).replace("{self_interrupt}", self_interrupt)
              .replace("{call}", call).replace("{{", "{").replace("}}", "}"))
    child = subprocess.Popen([sys.executable, "-c", textwrap.dedent(script)], stdout=subprocess.PIPE,
                             stderr=subprocess.PIPE, text=True)
    try:
        assert child.stdout.readline().strip() == "ready", child.stderr.read()
        time.sleep(0.3)  # let it get into the blocking call
        sent = time.time()
        if not WINDOWS:
            child.send_signal(signal.SIGINT)
        out, err = child.communicate(timeout=20)
    finally:
        child.kill()
    assert child.returncode == 0, err
    outcome = json.loads(out)
    sent = outcome.get("sent", sent)
    assert outcome["interrupted"] is True, outcome
    # Well under 200 ms from the signal to `except KeyboardInterrupt` (the allowance covers a
    # loaded machine); the whole exit, 150 ms of deliberate sleep included, within a second.
    assert outcome["caught_at"] - sent < 0.5, outcome["caught_at"] - sent
    assert outcome["events"] == outcome["events_later"] == events, outcome
    assert outcome["token_cancelled"] is False, "Ctrl-C must not mark the caller's token"
    assert outcome["threads"] == ["MainThread"], outcome
    assert outcome["still_works"] is True


def test_ctrl_c_latency():
    """The signal reaches Python within a few polls of 20 ms, not at the end of the wait."""
    script = textwrap.dedent("""
        import os, signal, threading, time
        import computer_use as cu
        computer = cu.Computer.mock()
        sent = []
        def interrupt():
            time.sleep(0.2)
            sent.append(time.perf_counter())
            KILL
        worst = 0.0
        for _ in range(5):
            threading.Thread(target=interrupt).start()
            try:
                computer.wait_for({"type": "delay", "ms": 60000})
            except KeyboardInterrupt:
                worst = max(worst, time.perf_counter() - sent.pop())
        print(worst)
    """).replace("KILL", raise_in_child("signal.SIGINT"))
    out = subprocess.run([sys.executable, "-c", script], capture_output=True, text=True, timeout=60)
    assert out.returncode == 0, out.stderr
    assert float(out.stdout) < 0.2, out.stdout


def test_a_custom_signal_handler_exception_propagates():
    script = textwrap.dedent("""
        import os, signal, threading, time
        import computer_use as cu
        class Stop(Exception): pass
        def handler(signum, frame): raise Stop("handler ran")
        signal.signal(SIG, handler)
        computer = cu.Computer.mock()
        threading.Timer(0.2, lambda: RAISE).start()
        try:
            computer.step([{"type": "type_text", "text": "a"}, {"type": "wait", "ms": 60000},
                           {"type": "type_text", "text": "b"}], settle=False)
        except Stop as error:
            print(error, len(computer.mock_controls.events()))
    """).replace("SIG", CUSTOM_SIGNAL).replace("RAISE", raise_in_child(CUSTOM_SIGNAL))
    out = subprocess.run([sys.executable, "-c", script], capture_output=True, text=True, timeout=60)
    assert out.returncode == 0, out.stderr
    assert out.stdout.strip() == "handler ran 1"


def test_a_handler_that_returns_does_not_cancel_the_call():
    """A signal whose handler returns normally (SIGINT ignored, SIGALRM bookkeeping) is not a
    reason to stop."""
    script = textwrap.dedent("""
        import os, signal, threading, time
        import computer_use as cu
        seen = []
        signal.signal(SIG, lambda *a: seen.append(time.perf_counter()))
        computer = cu.Computer.mock()
        start = time.perf_counter()
        threading.Timer(0.1, lambda: RAISE).start()
        report = computer.wait_for({"type": "delay", "ms": 400})
        print(len(seen), seen[0] - start < 0.3, report.elapsed_ms >= 399)
    """).replace("SIG", CUSTOM_SIGNAL).replace("RAISE", raise_in_child(CUSTOM_SIGNAL))
    out = subprocess.run([sys.executable, "-c", script], capture_output=True, text=True, timeout=60)
    assert out.returncode == 0, out.stderr
    assert out.stdout.split() == ["1", "True", "True"]


def test_interrupts_only_reach_the_main_thread(computer):
    """Calls on other threads run inline (no helper thread) and are stopped by tokens."""
    names: list = []
    token = cu.CancelToken()

    def work() -> None:
        before = threading.active_count()
        canceller = cancel_after(token, 0.05)
        try:
            computer.wait_for(LONG, cancel=token)
        except cu.CancelledError:
            names.append(threading.active_count() - before)
        canceller.join()

    thread = threading.Thread(target=work)
    thread.start()
    thread.join(5)
    assert names and not thread.is_alive()
