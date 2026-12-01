"""asyncio front end: every blocking call of a :class:`~computer_use.Computer`, awaitable.

::

    import asyncio
    from computer_use.aio import AsyncComputer

    async def main() -> None:
        async with AsyncComputer() as computer:          # AsyncComputer.mock() in tests
            await computer.click(640, 400)
            result = await computer.step({"type": "key", "chord": "cmd+s"}, observe=True)
            print(result.observation)
            await asyncio.wait_for(computer.wait_for_element('button[title="Done"]'), 10)

    asyncio.run(main())

How it works
------------

* Each call runs on a worker thread (the native code releases the GIL), so the event loop is
  never blocked.
* **Ordering.** An ``AsyncComputer`` owns one worker thread and a FIFO queue: calls run one at
  a time, in the order they were *started* (the order the coroutines first ran). Two calls
  awaited one after the other hit the computer in that order, and so do the members of an
  ``asyncio.gather(c.click(..), c.type(..))`` (left to right) — input is never interleaved or
  reordered. The price is that a long ``wait_for`` holds up later calls on the same
  ``AsyncComputer``; use a second one (``AsyncComputer(computer.computer)``) for independent
  work such as a watchdog screenshot loop.
* **Cancellation.** Cancelling the awaiting task (``task.cancel()``, ``asyncio.wait_for``,
  ``asyncio.timeout``) raises ``asyncio.CancelledError`` in it as usual. A call still waiting
  in the queue is dropped without running. A running ``settle`` / ``act_and_settle`` /
  ``wait_for*`` / ``step`` / ``Subscription.next`` is stopped through its
  :class:`~computer_use.CancelToken` and its thread is free within milliseconds; the other
  calls are short and simply finish (their result is discarded).
* Results are the same objects the synchronous API returns. Their own methods
  (``Element.press()``, ``Observation.click()``, ``Screenshot.png()``) are synchronous; run
  them in order with the rest via ``await computer.run(element.press)``.
* Errors are the same :mod:`computer_use.errors` exceptions.
"""

from __future__ import annotations

import asyncio
import functools
from concurrent.futures import Executor, ThreadPoolExecutor
from typing import Any, Callable, Optional

from ._native import CancelToken, Computer, Observer, Subscription

__all__ = ["AsyncComputer", "AsyncObserver"]

#: Calls that accept ``cancel=`` and stop when it fires.
_CANCELLABLE = frozenset({
    "settle", "act_and_settle", "wait_for", "wait_for_element", "wait_for_text",
    "wait_for_window", "step", "next",
})
#: ``Computer`` attributes that are not turned into coroutines by ``__getattr__``.
_NOT_ASYNC = frozenset({"system", "mock", "connect", "observer", "tool_executor"})


def _is_cancellable(func: Callable[..., Any]) -> bool:
    return (getattr(func, "__name__", None) in _CANCELLABLE
            and isinstance(getattr(func, "__self__", None), (Computer, Subscription)))


async def _run(executor: Optional[Executor], func: Callable[..., Any], args: tuple,
               kwargs: dict) -> Any:
    """Run ``func`` on ``executor`` and await it; cancelling the awaiting task stops the call."""
    token = None
    if _is_cancellable(func):
        outer = kwargs.get("cancel")
        if outer is None:
            token = CancelToken()
        elif isinstance(outer, CancelToken):
            # A child token: cancelling the task must not mark a token the caller may reuse.
            token = outer.child()
        if token is not None:  # (anything else is left for the call to reject)
            kwargs = {**kwargs, "cancel": token}
    future = asyncio.get_running_loop().run_in_executor(
        executor, functools.partial(func, *args, **kwargs))
    try:
        return await future
    except asyncio.CancelledError:
        # Not yet started: the queue entry was cancelled with the future. Running: stop it.
        if token is not None:
            token.cancel("the awaiting task was cancelled")
        raise


async def _next_event(subscription: Subscription) -> Any:
    """``Subscription.__anext__``: the next event, read on a thread of its own."""
    event = await _run(None, subscription.next, (None,), {})
    if event is None:  # only when the stream is closed (there is no timeout)
        raise StopAsyncIteration
    return event


class AsyncObserver:
    """A stateful :class:`~computer_use.Observer` whose turns run on its computer's queue."""

    def __init__(self, observer: Observer, executor: Executor) -> None:
        self._observer = observer
        self._executor = executor

    @property
    def observer(self) -> Observer:
        """The wrapped synchronous observer (pass it to ``Computer.step(observer=...)``)."""
        return self._observer

    async def observe(self, options: Any = None, **render: Any) -> Any:
        """One turn; see :meth:`computer_use.Observer.observe`."""
        return await _run(self._executor, self._observer.observe, (options,), render)

    async def reset(self) -> None:
        """Forget everything; the next turn is a first turn."""
        await _run(self._executor, self._observer.reset, (), {})

    async def set_options(self, options: Any = None, **changes: Any) -> None:
        """Change the observe options for later turns."""
        await _run(self._executor, self._observer.set_options, (options,), changes)

    @property
    def turns(self) -> int:
        return self._observer.turns

    @property
    def last(self) -> Any:
        return self._observer.last

    def __repr__(self) -> str:
        return f"<AsyncObserver turns={self.turns}>"


class AsyncComputer:
    """An awaitable view of a :class:`~computer_use.Computer` (see the module docs).

    Every blocking ``Computer`` method is available as a coroutine with the same arguments and
    result. ``kind`` and ``mock_controls`` are plain properties, ``observer()`` returns an
    :class:`AsyncObserver`, and ``tool_executor()`` the synchronous executor (run its calls
    with :meth:`run`).
    """

    def __init__(self, computer: Optional[Computer] = None, *,
                 executor: Optional[Executor] = None) -> None:
        """Wrap ``computer`` (default: this machine). ``executor`` replaces the private
        single-thread FIFO; ordering is only guaranteed with a single-thread executor."""
        self._computer = Computer() if computer is None else computer
        self._closed = False
        self._owns_executor = executor is None
        self._executor: Executor = executor if executor is not None else ThreadPoolExecutor(
            max_workers=1, thread_name_prefix="computer-use")

    @classmethod
    def system(cls) -> "AsyncComputer":
        """The real system computer."""
        return cls(Computer.system())

    @classmethod
    def mock(cls) -> "AsyncComputer":
        """An in-memory fake computer, for tests."""
        return cls(Computer.mock())

    @classmethod
    async def connect(cls, socket: Any = None) -> "AsyncComputer":
        """Connect to a cu-daemon without blocking the event loop."""
        return cls(await asyncio.to_thread(Computer.connect, socket))

    @property
    def computer(self) -> Computer:
        """The wrapped synchronous computer."""
        return self._computer

    @property
    def kind(self) -> str:
        return self._computer.kind

    @property
    def mock_controls(self) -> Any:
        return self._computer.mock_controls

    async def run(self, func: Callable[..., Any], /, *args: Any, **kwargs: Any) -> Any:
        """Run any blocking callable on this computer's queue, in order with its other calls:
        ``await computer.run(element.press)``, ``await computer.run(shot.save, "a.png")``."""
        return await _run(self._executor, func, args, kwargs)

    def observer(self, options: Any = None, **kwargs: Any) -> AsyncObserver:
        """A stateful observer whose turns run on this computer's queue."""
        return AsyncObserver(self._computer.observer(options, **kwargs), self._executor)

    def tool_executor(self, *args: Any, **kwargs: Any) -> Any:
        """The synchronous :class:`~computer_use.ToolExecutor`; ``await computer.run(
        tool.execute, call)`` runs a call in order with the rest."""
        return self._computer.tool_executor(*args, **kwargs)

    async def step(self, actions: Any = None, **kwargs: Any) -> Any:
        """See :meth:`computer_use.Computer.step`; ``observer`` may be an
        :class:`AsyncObserver`."""
        observer = kwargs.get("observer")
        if isinstance(observer, AsyncObserver):
            kwargs["observer"] = observer.observer
        return await _run(self._executor, self._computer.step, (actions,), kwargs)

    def __getattr__(self, name: str) -> Any:
        # Everything not defined above: a `Computer` method becomes a coroutine function.
        if name.startswith("_") or name in _NOT_ASYNC:
            raise AttributeError(f"{type(self).__name__!r} object has no attribute {name!r}")
        method = getattr(self._computer, name)
        if not callable(method):
            return method
        executor = self._executor

        @functools.wraps(method)
        async def call(*args: Any, **kwargs: Any) -> Any:
            return await _run(executor, method, args, kwargs)

        self.__dict__[name] = call  # next lookup skips __getattr__
        return call

    def __dir__(self) -> list:
        names = set(super().__dir__())
        names.update(n for n in dir(self._computer) if not n.startswith("_"))
        return sorted(names)

    async def aclose(self) -> None:
        """Release held keys and buttons, then stop the worker thread (calls still queued are
        dropped). Idempotent."""
        if self._closed:
            return
        self._closed = True
        try:
            await _run(self._executor, self._computer.release_all, (), {})
        finally:
            if self._owns_executor:
                await asyncio.to_thread(
                    self._executor.shutdown, wait=True, cancel_futures=True)

    async def __aenter__(self) -> "AsyncComputer":
        return self

    async def __aexit__(self, *exc_info: Any) -> bool:
        await self.aclose()
        return False

    def __repr__(self) -> str:
        return f"<AsyncComputer kind={self._computer.kind}>"
