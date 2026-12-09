//! The run loop of one omatik run and the traits of its adapters.
//!
//! Nothing here starts a runtime, opens a file or talks to the network:
//! every effect goes through an adapter the host hands in.
