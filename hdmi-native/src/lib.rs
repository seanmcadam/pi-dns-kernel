//! Host-testable Pi 4 HDMI modeset plan.
//!
//! [`hdmi_native_plan`] lists the register writes Linux vc4 would make
//! for one mode on HDMI1. [`hdmi_native_apply`] chooses the scanout
//! memory, the display-list slot, and the order those writes are issued.
//! Neither module touches hardware.

#![cfg_attr(not(test), no_std)]

pub mod hdmi_native_apply;
pub mod hdmi_native_plan;

#[cfg(test)]
#[path = "../../kernel/src/hdmi_phy.rs"]
mod kernel_phy;
