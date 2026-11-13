//! Peer connection setup for LiveKit.
//!
//! # Codecs
//!
//! Opus and VP8 only — what the app can encode and decode. LiveKit also offers
//! `audio/red` for audio a browser published with redundancy; leaving RED
//! unregistered makes the SFU strip it to plain Opus for us instead of sending
//! something we would have to unwrap.
//!
//! # Header extensions
//!
//! `ssrc-audio-level` is what LiveKit's active-speaker detection reads. Without
//! it we are audible but never "speaking" — the same trap as in Mattermost
//! Calls. `sdes:mid` lets the SFU demux before SSRCs are signalled.

use std::sync::Arc;
use std::time::Duration;

use livekit_protocol::IceServer;
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::MediaEngine;
use webrtc::api::setting_engine::SettingEngine;
use webrtc::api::APIBuilder;
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::interceptor::registry::Registry;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtp_transceiver::rtp_codec::{
    RTCRtpCodecCapability, RTCRtpCodecParameters, RTCRtpHeaderExtensionCapability, RTPCodecType,
};
use webrtc::rtp_transceiver::RTCPFeedback;

use crate::error::Result;

pub const OPUS_PAYLOAD_TYPE: u8 = 111;
pub const OPUS_CLOCK_RATE: u32 = 48_000;
pub const OPUS_CHANNELS: u16 = 2;
pub const OPUS_FMTP: &str = "minptime=10;useinbandfec=1";
pub const VP8_PAYLOAD_TYPE: u8 = 96;

const AUDIO_LEVEL_EXT: &str = "urn:ietf:params:rtp-hdrext:ssrc-audio-level";
const MID_EXT: &str = "urn:ietf:params:rtp-hdrext:sdes:mid";

pub fn opus_capability() -> RTCRtpCodecCapability {
    RTCRtpCodecCapability {
        mime_type: "audio/opus".to_owned(),
        clock_rate: OPUS_CLOCK_RATE,
        channels: OPUS_CHANNELS,
        sdp_fmtp_line: OPUS_FMTP.to_owned(),
        rtcp_feedback: vec![],
    }
}

pub fn vp8_capability() -> RTCRtpCodecCapability {
    let fb = |typ: &str, parameter: &str| RTCPFeedback {
        typ: typ.to_owned(),
        parameter: parameter.to_owned(),
    };
    RTCRtpCodecCapability {
        mime_type: "video/VP8".to_owned(),
        clock_rate: 90_000,
        channels: 0,
        sdp_fmtp_line: String::new(),
        rtcp_feedback: vec![
            fb("goog-remb", ""),
            fb("ccm", "fir"),
            fb("nack", ""),
            fb("nack", "pli"),
        ],
    }
}

fn media_engine() -> Result<MediaEngine> {
    let mut m = MediaEngine::default();
    m.register_codec(
        RTCRtpCodecParameters {
            capability: opus_capability(),
            payload_type: OPUS_PAYLOAD_TYPE,
            ..Default::default()
        },
        RTPCodecType::Audio,
    )?;
    m.register_codec(
        RTCRtpCodecParameters {
            capability: vp8_capability(),
            payload_type: VP8_PAYLOAD_TYPE,
            ..Default::default()
        },
        RTPCodecType::Video,
    )?;
    m.register_header_extension(
        RTCRtpHeaderExtensionCapability {
            uri: AUDIO_LEVEL_EXT.to_owned(),
        },
        RTPCodecType::Audio,
        None,
    )?;
    for kind in [RTPCodecType::Audio, RTPCodecType::Video] {
        m.register_header_extension(
            RTCRtpHeaderExtensionCapability {
                uri: MID_EXT.to_owned(),
            },
            kind,
            None,
        )?;
    }
    Ok(m)
}

/// One peer connection. LiveKit uses two — publisher and subscriber — each
/// built here with the ICE servers from the `JoinResponse`.
pub async fn peer_connection(ice_servers: &[IceServer]) -> Result<Arc<RTCPeerConnection>> {
    // webrtc's DTLS goes through rustls' process-wide provider; without it the
    // handshake thread panics and the call silently never connects.
    mattermost_api::tls::install_crypto_provider();

    let mut m = media_engine()?;
    let registry = register_default_interceptors(Registry::new(), &mut m)?;
    // A network change (Wi-Fi to cable, a VPN) kills the path at once, yet
    // webrtc's defaults wait ~30 s before calling it Failed, and only Failed
    // starts a rejoin. Browsers notice in a few seconds; so do we.
    let mut settings = SettingEngine::default();
    settings.set_ice_timeouts(
        Some(Duration::from_secs(3)),
        Some(Duration::from_secs(6)),
        Some(Duration::from_secs(1)),
    );
    let api = APIBuilder::new()
        .with_media_engine(m)
        .with_interceptor_registry(registry)
        .with_setting_engine(settings)
        .build();
    let config = RTCConfiguration {
        ice_servers: ice_servers
            .iter()
            .map(|s| RTCIceServer {
                urls: s.urls.clone(),
                username: s.username.clone(),
                credential: s.credential.clone(),
            })
            .collect(),
        ..Default::default()
    };
    Ok(Arc::new(api.new_peer_connection(config).await?))
}

#[cfg(test)]
mod tests {
    #[test]
    fn media_engine_builds() {
        // Payload types or extensions that collide fail here, not mid-call.
        assert!(super::media_engine().is_ok());
    }
}
