use skyfire_hls::{HlsConfig, HlsSession};
use skyfire_ts::{DemuxEvent, TsDemux};

fn source(slug: &str) -> Vec<u8> {
    let path = format!(
        "{}/../../fixtures/streams/{slug}.ts",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(path).unwrap()
}

fn remuxed(data: &[u8]) -> Vec<u8> {
    let mut session = HlsSession::new(HlsConfig::vod());
    for chunk in data.chunks(188 * 64) {
        session.feed(chunk);
    }
    session.finish();
    let playlist = session.playlist();
    playlist
        .lines()
        .filter(|l| !l.starts_with('#'))
        .flat_map(|name| session.segment(name).unwrap().to_vec())
        .collect()
}

fn declared_pids(ts: &[u8]) -> Vec<u16> {
    let mut demux = TsDemux::new(broadcast_core::Profile::Server);
    demux.feed(ts);
    demux.finish();
    let mut pids = Vec::new();
    while let Some(ev) = demux.poll_event() {
        if let DemuxEvent::ProgramDeclared { components, .. } = ev {
            pids = components
                .iter()
                .map(|c| c.elementary_pid().value())
                .collect();
        }
    }
    pids.sort_unstable();
    pids
}

/// Subtitle tracks join the demux in data-arrival order (transmux #5078);
/// the remux must keep their source PIDs, and keep a declared service that
/// never carried data (transmux #5105).
#[test]
fn remux_keeps_source_pids_and_idle_declared_services() {
    for slug in ["m6", "france-2", "arte", "tf-1"] {
        let data = source(slug);
        assert_eq!(
            declared_pids(&remuxed(&data)),
            declared_pids(&data),
            "{slug}"
        );
    }
}
