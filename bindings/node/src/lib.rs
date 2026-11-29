//! Node.js bindings for the computer-use toolkit, built with napi-rs.
//!
//! This crate is the native half of the `computer-use-native` npm package. It exposes
//! `NativeComputer`, `NativeFrame`, `NativeObservation`, `NativeObserver`, `NativeSubscription`
//! and `NativeDaemon`; the JavaScript half
//! (`lib/`) wraps them in the public `Computer` API, maps errors onto `Error` subclasses and
//! adds the model-provider tool adapters.
//!
//! Blocking backend calls run on the libuv thread pool ([`task::Job`]) and settle a Promise;
//! calls that take microseconds also have `*Sync` twins. Frame pixels are handed to JavaScript
//! as an external `Buffer` over the capture backend's own allocation.

// The `#[napi]` registrations that reference exported functions are compiled out under test.
#![cfg_attr(test, allow(dead_code))]

mod bridge;
mod computer;
mod error;
mod events;
mod frame;
mod json;
mod num;
mod task;
mod testing;
