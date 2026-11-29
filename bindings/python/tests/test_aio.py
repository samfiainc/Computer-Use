"""computer_use.aio: every call awaitable, in order, and stoppable by task cancellation."""

from __future__ import annotations

import asyncio
import threading
import time

import pytest

import computer_use as cu
from computer_use.aio import AsyncComputer, AsyncObserver

LONG = {"type": "delay", "ms": 60_000}
QUICK = {"quiet_ms": 5, "max_wait_ms": 500, "reaction_window_ms": 0, "poll_ms": 1}


def run(coroutine):
    return asyncio.run(coroutine)


def typed(computer: AsyncComputer) -> list:
    return [e["text"] for e in computer.mock_controls.events() if e["type"] == "type_text"]


def worker_threads() -> list:
    return [t for t in threading.enumerate() if t.name.startswith("computer-use")]


async def idle(computer: AsyncComputer, within: float = 0.5) -> float:
    """How long the computer's queue takes to serve a trivial call (it is busy until the
    running call ends)."""
    start = time.perf_counter()
    await asyncio.wait_for(computer.position(), within)
    return time.perf_counter() - start


def test_calls_return_what_the_sync_api_returns():
    async def main():
        async with AsyncComputer.mock() as computer:
            assert computer.kind == "mock" and isinstance(computer.computer, cu.Computer)
            assert await computer.click(10, 20) is None
            assert await computer.position() == (10.0, 20.0)
            shot = await computer.screenshot(max_dimension=64)
            assert isinstance(shot, cu.Screenshot) and len(await computer.run(shot.png)) > 100
            ok = await computer.find_one('button[title="OK"]')
            await computer.run(ok.press)
            assert (await computer.observe(ocr="off")).mark(2)["label"] == "OK"
            report = await computer.settle(**QUICK)
            assert type(report) is cu.SettleReport and report.screenshot is not None
            waited = await computer.wait_for_element("button", "enabled", timeout=1)
            assert waited.value["title"] == "OK"
            result = await computer.step({"type": "key", "chord": "tab"}, settle=QUICK, observe=True)
            assert result.performed == 1 and len(result.observation) == 2
            assert [e["type"] for e in computer.mock_controls.events()] == [
                "mouse_move", "mouse_down", "mouse_up", "element_action", "key_down", "key_up"]
            assert repr(computer) == "<AsyncComputer kind=mock>"
            assert "click" in dir(computer) and "wait_for" in dir(computer)
            with pytest.raises(AttributeError):
                computer.no_such_method
            with pytest.raises(AttributeError):
                computer._private
        return computer

    computer = run(main())
    assert computer.mock_controls.release_all_count() == 1  # `async with` releases, like `with`


def test_awaited_calls_hit_the_computer_in_order():
    async def main():
        async with AsyncComputer.mock() as computer:
            for i in range(50):
                await computer.type(f"s{i}")
            assert typed(computer) == [f"s{i}" for i in range(50)]
            computer.mock_controls.clear_events()
            # gather: left to right, never interleaved, even mixed with slow calls.
            calls = []
            for i in range(100):
                calls.append(computer.type(f"g{i}"))
                if i % 10 == 0:
                    calls.append(computer.wait_for({"type": "delay", "ms": 2}))
            await asyncio.gather(*calls)
            assert typed(computer) == [f"g{i}" for i in range(100)]
            computer.mock_controls.clear_events()
            # Tasks: in the order they were created.
            tasks = [asyncio.create_task(computer.type(f"t{i}")) for i in range(50)]
            await asyncio.gather(*reversed(tasks))
            assert typed(computer) == [f"t{i}" for i in range(50)]

    run(main())


def test_one_worker_thread_per_computer_and_the_loop_keeps_running():
    async def main():
        ticks = 0

        async def ticker():
            nonlocal ticks
            while True:
                ticks += 1
                await asyncio.sleep(0.005)

        async with AsyncComputer.mock() as computer:
            beat = asyncio.create_task(ticker())
            names = set()
            for _ in range(20):
                names.add(await computer.run(lambda: threading.current_thread().name))
            assert len(names) == 1 and names.pop().startswith("computer-use")
            before = ticks
            await computer.wait_for({"type": "delay", "ms": 200})
            assert ticks - before > 15, ticks - before  # the event loop was not blocked
            beat.cancel()

    run(main())


def test_cancelling_the_task_stops_the_running_wait():
    async def main():
        async with AsyncComputer.mock() as computer:
            await computer.type("before")
            task = asyncio.create_task(computer.wait_for(LONG))
            await asyncio.sleep(0.05)
            start = time.perf_counter()
            task.cancel()
            with pytest.raises(asyncio.CancelledError):
                await task
            assert task.cancelled() and time.perf_counter() - start < 0.1
            # The worker thread really stopped waiting: the queue serves the next call at once.
            assert await idle(computer) < 0.25
            await computer.type("after")
            assert typed(computer) == ["before", "after"]

    run(main())
    assert worker_threads() == []


@pytest.mark.parametrize("call", [
    lambda c: c.settle(quiet_ms=60_000, max_wait_ms=60_000),
    lambda c: c.act_and_settle([{"type": "type_text", "text": "a"}, {"type": "wait", "ms": 60_000},
                                {"type": "type_text", "text": "never"}]),
    lambda c: c.step([{"type": "type_text", "text": "a"}, {"type": "wait", "ms": 60_000},
                      {"type": "type_text", "text": "never"}], settle=False),
    lambda c: c.step({"type": "type_text", "text": "a"}, wait_for=LONG, settle=False),
    lambda c: c.wait_for_element("slider", timeout=60),
    lambda c: c.wait_for_text("never shown", timeout=60),
    lambda c: c.wait_for_window("never shown", timeout=60),
], ids=["settle", "act_and_settle", "step-actions", "step-wait", "element", "text", "window"])
def test_timeouts_stop_every_cancellable_call(call):
    async def main():
        async with AsyncComputer.mock() as computer:
            start = time.perf_counter()
            with pytest.raises(asyncio.TimeoutError):
                await asyncio.wait_for(call(computer), 0.1)
            assert time.perf_counter() - start < 0.4
            assert await idle(computer) < 0.25
            assert "never" not in typed(computer)
            await asyncio.sleep(0.1)
            assert "never" not in typed(computer)

    run(main())


def test_a_queued_call_that_is_cancelled_never_runs():
    async def main():
        async with AsyncComputer.mock() as computer:
            blocker = asyncio.create_task(computer.wait_for({"type": "delay", "ms": 150}))
            await asyncio.sleep(0.02)
            queued = asyncio.create_task(computer.type("dropped"))
            kept = asyncio.create_task(computer.type("kept"))
            await asyncio.sleep(0.02)
            queued.cancel()
            await blocker
            await kept
            with pytest.raises(asyncio.CancelledError):
                await queued
            assert typed(computer) == ["kept"]

    run(main())


def test_the_callers_token_still_works_and_is_not_marked_by_task_cancellation():
    async def main():
        async with AsyncComputer.mock() as computer:
            token = cu.CancelToken()
            task = asyncio.create_task(computer.wait_for(LONG, cancel=token))
            await asyncio.sleep(0.05)
            task.cancel()
            with pytest.raises(asyncio.CancelledError):
                await task
            assert token.cancelled is False and await idle(computer) < 0.25
            # Firing the token is a toolkit cancellation, not a task cancellation.
            asyncio.get_running_loop().call_later(0.05, token.cancel, "stop button")
            with pytest.raises(cu.CancelledError, match="stop button"):
                await computer.wait_for(LONG, cancel=token)

    run(main())


def test_exceptions_are_the_toolkit_exceptions():
    async def main():
        async with AsyncComputer.mock() as computer:
            with pytest.raises(cu.InvalidArgumentError):
                await computer.key("cmd+nosuchkey")
            with pytest.raises(cu.TimedOutError) as info:
                await computer.wait_for_element("slider", timeout=0.02, poll=0.001)
            assert isinstance(info.value, TimeoutError) and info.value.seconds > 0
            with pytest.raises(cu.NotFoundError):
                await computer.find_one("slider")
            with pytest.raises(cu.StaleElementError):
                await computer.press("gone")
            with pytest.raises(TypeError):
                await computer.click("not", "numbers")
            with pytest.raises(cu.UnsupportedError):
                await computer.subscribe("focus")
            with pytest.raises(ZeroDivisionError):
                await computer.run(lambda: 1 / 0)
            with pytest.raises(TypeError):
                await computer.wait_for({"type": "delay", "ms": 1}, cancel="not a token")
            computer.mock_controls.set_trusted(False)
            with pytest.raises(PermissionError):
                await computer.tree()
            assert computer.mock_controls.events() == []
            await computer.type("still fine")

    run(main())


def test_async_observer_and_step():
    async def main():
        async with AsyncComputer.mock() as computer:
            observer = computer.observer(ocr="off")
            assert isinstance(observer, AsyncObserver) and isinstance(observer.observer, cu.Observer)
            first = await observer.observe()
            second = await observer.observe(format="compact")
            assert (first.turn, first.full, second.turn, second.text) == (1, True, 2, "no changes\n")
            stepped = await computer.step(settle=False, observe=True, observer=observer)
            assert stepped["observation"]["turn"] == 3 and observer.turns == 3
            stepped = await computer.step(settle=False, observe=True, observer=observer.observer)
            assert stepped["observation"]["turn"] == 4 and len(observer.last) == 2
            await computer.click_mark(2)
            await observer.set_options(screenshot=True)
            assert (await observer.observe()).screenshot is not None
            await observer.reset()
            assert observer.turns == 0 and repr(observer) == "<AsyncObserver turns=0>"
            with pytest.raises(cu.InvalidArgumentError):
                computer.observer(ocr="sometimes")
            tool = computer.tool_executor("anthropic", settle=False)
            assert isinstance(tool, cu.ToolExecutor)

    run(main())


def test_subscription_as_an_async_iterator():
    async def main():
        with cu.MockDaemon() as daemon:
            computer = await AsyncComputer.connect(daemon.socket)
            assert computer.kind == "daemon"
            events = await computer.subscribe(["focus", "kill_switch"], interval=0.005)
            seen = []

            async def operator():
                await asyncio.sleep(0.05)
                daemon.set_kill_switch(True, "stop")
                await asyncio.sleep(0.05)
                daemon.set_kill_switch(False)
                await asyncio.sleep(0.05)
                events.close()

            asyncio.create_task(operator())
            async for event in events:
                assert type(event) is cu.Event
                seen.append((event.seq, event.event))
            assert seen == [(1, "focus_changed"), (2, "kill_switch"), (3, "kill_switch")]
            # Closed: iterating again ends at once.
            assert [e async for e in events] == []

            # A reader blocked in `anext` is stopped by cancelling its task.
            quiet = await computer.subscribe("kill_switch")
            reader = asyncio.create_task(quiet.__anext__())
            await asyncio.sleep(0.05)
            before = threading.active_count()
            reader.cancel()
            with pytest.raises(asyncio.CancelledError):
                await reader
            await asyncio.sleep(0.15)
            assert threading.active_count() <= before and quiet.closed is False
            with pytest.raises(asyncio.TimeoutError):
                await asyncio.wait_for(quiet.__anext__(), 0.05)
            quiet.close()
            await computer.aclose()

    run(main())


def test_aclose_is_idempotent_and_drops_queued_calls():
    async def main():
        computer = AsyncComputer.mock()
        await computer.type("x")
        await computer.aclose()
        await computer.aclose()
        with pytest.raises(RuntimeError):
            await computer.type("after close")
        return computer

    computer = run(main())
    assert typed(computer) == ["x"] and worker_threads() == []


def test_a_shared_executor_and_several_views_of_one_computer():
    async def main():
        from concurrent.futures import ThreadPoolExecutor

        sync = cu.Computer.mock()
        with ThreadPoolExecutor(max_workers=1) as pool:
            first, second = AsyncComputer(sync, executor=pool), AsyncComputer(sync, executor=pool)
            await asyncio.gather(first.type("a"), second.type("b"), first.type("c"))
            assert [e["text"] for e in sync.mock_controls.events()] == ["a", "b", "c"]
            await first.aclose()       # does not shut down an executor it does not own
            await second.type("d")
        # Independent queues: a long wait on one view does not hold up the other.
        slow, fast = AsyncComputer(sync), AsyncComputer(sync)
        waiting = asyncio.create_task(slow.wait_for(LONG))
        await asyncio.sleep(0.02)
        assert await idle(fast) < 0.25
        waiting.cancel()
        await asyncio.gather(waiting, return_exceptions=True)
        await slow.aclose()
        await fast.aclose()

    run(main())


def test_many_concurrent_cancellations_leave_nothing_behind():
    async def main():
        computers = [AsyncComputer.mock() for _ in range(8)]
        for _ in range(5):
            tasks = [asyncio.create_task(c.wait_for(LONG)) for c in computers for _ in range(4)]
            await asyncio.sleep(0.03)
            for task in tasks:
                task.cancel()
            done = await asyncio.gather(*tasks, return_exceptions=True)
            assert all(isinstance(d, asyncio.CancelledError) for d in done)
        for c in computers:
            assert await idle(c) < 0.5
            await c.aclose()

    start = time.perf_counter()
    run(main())
    assert time.perf_counter() - start < 5
    time.sleep(0.05)
    assert worker_threads() == []
