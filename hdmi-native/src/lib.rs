//! Host-testable Pi 4 HDMI modeset plan.
//!
//! [`hdmi_native_plan`] lists the register writes Linux vc4 would make
//! for one mode on HDMI1. It does not touch hardware.

#![cfg_attr(not(test), no_std)]

pub mod hdmi_native_plan;
