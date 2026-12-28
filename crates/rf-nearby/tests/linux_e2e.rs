//! Linux end-to-end loopback test for `rf-nearby`: QUIC/TLS 1.3 file transfer with
//! `blake3` payload verification, Unicode filenames, POSIX executable permissions, and clean
//! shutdown.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rf_nearby::{Config, Nearby, NearbyListener, NetStatus, Offer, Peer, SpeedResult, TransferResult, Visibility};

enum Ev {
    Offer(Offer),
    Finished(u64, TransferResult),
}

struct Listener(Mutex<Sender<Ev>>);

impl NearbyListener for Listener {
    fn peers_changed(&self, _: Vec<Peer>) {}
    fn offer(&self, offer: Offer) {
        let _ = self.0.lock().unwrap().send(Ev::Offer(offer));
    }
    fn receiving(&self, _: Offer) {}
    fn progress(&self, _: u64, done: u64, total: u64) {
        assert!(done <= total);
    }
    fn finished(&self, t: u64, r: TransferResult) {
        let _ = self.0.lock().unwrap().send(Ev::Finished(t, r));
    }
    fn pairing_code(&self, _: String, _: String) {}
    fn paired(&self, _: String, _: bool) {}
    fn visibility_changed(&self, _: Visibility) {}
    fn speed_measured(&self, _: String, _: SpeedResult) {}
    fn status(&self, _: NetStatus) {}
}

struct Device {
    nearby: Arc<Nearby>,
    events: Receiver<Ev>,
    _inbox: tempfile::TempDir,
    _state: tempfile::TempDir,
}

fn start_local(name: &str) -> Device {
    let state = tempfile::tempdir().unwrap();
    let inbox = tempfile::tempdir().unwrap();
    let (tx, rx) = channel();
    let cfg = Config {
        name: name.into(),
        os: "linux".into(),
        state_dir: state.path().to_string_lossy().into(),
        inbox: inbox.path().to_string_lossy().into(),
        auto_accept_trusted: false,
        port: 0,
        discovery: false,
        everyone_minutes: 0,
        local_only: true,
    };
    let nearby = Nearby::start(cfg, Arc::new(Listener(Mutex::new(tx)))).unwrap();
    Device { nearby, events: rx, _inbox: inbox, _state: state }
}

fn next(rx: &Receiver<Ev>) -> Ev {
    rx.recv_timeout(Duration::from_secs(20)).expect("timed out waiting for rf-nearby event")
}

fn hash_file(path: &Path) -> blake3::Hash {
    let bytes = std::fs::read(path).unwrap();
    blake3::hash(&bytes)
}

#[test]
fn loopback_quic_blake3_unicode_permissions_and_clean_shutdown() {
    let sender = start_local("omarchy-sender");
    let receiver = start_local("omarchy-receiver");
    receiver.nearby.set_visibility(Visibility::Everyone);

    let src = tempfile::tempdir().unwrap();
    let bundle = src.path().join("Paket_Üğşçö");
    std::fs::create_dir_all(&bundle).unwrap();

    let script = bundle.join("run_🚀.sh");
    let payload: Vec<u8> = (0..(4 * 1024 * 1024 + 321)).map(|i| ((i * 31) & 0xff) as u8).collect();
    std::fs::write(&script, &payload).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let expected_hash = hash_file(&script);

    let tx_id = sender
        .nearby
        .send_to_address(format!("127.0.0.1:{}", receiver.nearby.port()), vec![bundle.to_string_lossy().into()])
        .unwrap();

    let Ev::Offer(offer) = next(&receiver.events) else { panic!("receiver expected offer") };
    assert_eq!(offer.from_os, "linux");
    assert_eq!(offer.names, vec!["Paket_Üğşçö".to_string()]);

    let dest = tempfile::tempdir().unwrap();
    receiver.nearby.accept(offer.id, dest.path().to_string_lossy().into());

    let Ev::Finished(rx_id, rx_res) = next(&receiver.events) else { panic!("receiver expected finish") };
    assert_eq!(rx_id, offer.transfer);
    assert!(rx_res.ok, "{rx_res:?}");

    let Ev::Finished(tx_done_id, tx_res) = next(&sender.events) else { panic!("sender expected finish") };
    assert_eq!(tx_done_id, tx_id);
    assert!(tx_res.ok, "{tx_res:?}");

    let received_script = dest.path().join("Paket_Üğşçö/run_🚀.sh");
    assert_eq!(hash_file(&received_script), expected_hash);
    let mode = std::fs::metadata(&received_script).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755, "POSIX executable bits were not preserved across transfer");

    sender.nearby.stop();
    receiver.nearby.stop();
}
