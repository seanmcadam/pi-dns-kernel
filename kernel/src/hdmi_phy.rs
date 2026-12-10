//! Lane maps passed to `hdmi_native::hdmi_native_plan::phy_init`.
//! The register sequence lives there. Key 2 always uses the HDMI1 map.

/// `bcm2711_hdmi0_variant.phy_lane_mapping` in `vc4_hdmi.c`.
pub const HDMI0_LANES: [u8; 4] = [0, 1, 2, 3];
/// `bcm2711_hdmi1_variant.phy_lane_mapping`.
pub const HDMI1_LANES: [u8; 4] = [1, 0, 3, 2];
