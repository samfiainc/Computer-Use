"""Shared fixtures. Every test runs against the in-memory mock; nothing touches the real Mac."""

from __future__ import annotations

import pytest

import computer_use as cu


@pytest.fixture
def computer() -> cu.Computer:
    return cu.Computer.mock()


@pytest.fixture
def events(computer: cu.Computer):
    """Return a function that takes (and clears) the mock's recorded events."""
    return computer.mock_controls.take_events
