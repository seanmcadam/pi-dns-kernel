//! BCM2711 HDMI lane maps for `vc5_hdmi_phy_init`.
//!
//! The register sequence lives in `hdmi-native` (`phy_init`). The warm
//! path passes these variant maps. Key 2 always uses the HDMI1 map.

/// `bcm2711_hdmi0_variant.phy_lane_mapping` in `vc4_hdmi.c`.
pub const HDMI0_LANES: [u8; 4] = [0, 1, 2, 3];
/// `bcm2711_hdmi1_variant.phy_lane_mapping`.
pub const HDMI1_LANES: [u8; 4] = [1, 0, 3, 2];
