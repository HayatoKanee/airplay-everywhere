//! Verify that the library forwards the advertised control socket and binary
//! plists through the same callbacks used by the receiver. No media is sent.
use super::tests::{PEER, buffered, realtime, setup};
use super::*;
use shairplay::{
    AirPlayMode, AudioFormat, AudioHandler, AudioSession, BindConfig, MdnsScope, RaopServer,
};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::timeout,
};

struct Probe(Arc<Group>);
impl AudioHandler for Probe {
    fn audio_init(&self, _: AudioFormat) -> Box<dyn AudioSession> {
        panic!("unexpected untimed session")
    }
    fn external_clock(&self) -> bool {
        true
    }
    fn timed_session(&self, peer: IpAddr, kind: u64) -> Option<Arc<dyn TimedSession>> {
        assert!(peer.is_loopback());
        self.0.session(PEER.into(), kind)
    }
}

async fn request(
    control: &mut BufReader<TcpStream>,
    op: &str,
    seq: u8,
    body: Option<Value>,
) -> Option<Value> {
    let mut data = Vec::new();
    if let Some(v) = body {
        plist::to_writer_binary(&mut data, &v).unwrap();
    }
    let line = format!(
        "{op} RTSP/1.0\r\nCSeq: {seq}\r\nContent-Type: application/x-apple-binary-plist\r\nContent-Length: {}\r\n\r\n",
        data.len()
    );
    control.get_mut().write_all(line.as_bytes()).await.unwrap();
    control.get_mut().write_all(&data).await.unwrap();
    let mut response = String::new();
    while !response.ends_with("\r\n\r\n") {
        assert_ne!(control.read_line(&mut response).await.unwrap(), 0);
    }
    assert!(response.starts_with("RTSP/1.0 200"), "{op} {response}");
    let len = response
        .lines()
        .find_map(|line| line.strip_prefix("Content-Length: "))
        .map(|s| s.parse::<usize>().unwrap())
        .unwrap_or(0);
    if len == 0 {
        return None;
    }
    let mut data = vec![0; len];
    control.read_exact(&mut data).await.unwrap();
    Some(plist::from_bytes(&data).unwrap())
}

fn dict<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Dictionary(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

async fn exchange(kind: u64) {
    let (g, _rx) = setup();
    let ip = Ipv4Addr::LOCALHOST;
    let bind = BindConfig::new().addrs([IpAddr::V4(ip)]);
    let mut server = RaopServer::builder()
        .name("Clock test")
        .mode(AirPlayMode::AirPlay2)
        .mdns_scope(MdnsScope::from_bind(&bind))
        .bind(bind)
        .build(Arc::new(Probe(g.clone())))
        .unwrap();
    server.start().await.unwrap();
    let info = server.service_info();
    assert!(
        info.airplay_txt
            .iter()
            .any(|(k, v)| k == "cn" && v == "0,1,2")
    );
    assert!(
        info.airplay_txt
            .iter()
            .any(|(k, v)| k == "model" && v == "AirPlay Everywhere Speaker")
    );
    let mut c = BufReader::new(TcpStream::connect((ip, info.port)).await.unwrap());
    let info = request(&mut c, "GET /info", 1, None).await.unwrap();
    let info = info.as_dictionary().unwrap();
    assert_eq!(
        info["model"].as_string(),
        Some("AirPlay Everywhere Speaker")
    );
    assert!(!info.contains_key("displays"));
    assert_eq!(info["pk"].as_data().unwrap().len(), 32);
    let features = info["features"].as_unsigned_integer().unwrap();
    assert_eq!(info["audioLatencies"].as_array().unwrap().len(), 1);
    assert_ne!(features & (1 << 41), 0);
    let stream = dict([
        ("type", Value::Integer(kind.into())),
        ("shk", Value::Data(vec![0x42; 32])),
    ]);
    let setup = dict([("streams", Value::Array(vec![stream]))]);
    let reply = request(&mut c, "SETUP /stream", 2, Some(setup))
        .await
        .unwrap();
    let response = reply.as_dictionary().unwrap()["streams"]
        .as_array()
        .unwrap()[0]
        .as_dictionary()
        .unwrap();
    let port = response["controlPort"].as_unsigned_integer().unwrap() as u16;
    let media = response["dataPort"].as_unsigned_integer().unwrap() as u16;
    let anchor = || g.inner.lock().unwrap().session.as_ref().unwrap().anchor;
    if kind == 96 {
        let sender = UdpSocket::bind((ip, 0)).await.unwrap();
        sender.send_to(&realtime(1234), (ip, port)).await.unwrap();
        while anchor().is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    } else {
        request(&mut c, "SETRATEANCHORTIME /stream", 3, Some(buffered(1234))).await;
    }
    assert_eq!(anchor().unwrap().rtp, 1234);
    if kind == 103 {
        let range = dict([("flushUntilTS", Value::from(2345u32))]);
        request(&mut c, "FLUSHBUFFERED /stream", 4, Some(range)).await;
        let inner = g.inner.lock().unwrap();
        assert_eq!(inner.session.as_ref().unwrap().pending[0].until, 2345);
    } else {
        request(&mut c, "FLUSH /stream", 4, None).await;
    }
    assert!(anchor().is_none());
    request(&mut c, "TEARDOWN /stream", 5, None).await;
    assert!(g.inner.lock().unwrap().session.is_none());
    server.stop().await;
    // A dropped JoinHandle alone detaches its Tokio task. A reconnect must
    // be able to reclaim both ports even if no audio packets ever arrived.
    while UdpSocket::bind((ip, port)).await.is_err() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    if kind == 96 {
        while UdpSocket::bind((ip, media)).await.is_err() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    } else {
        while tokio::net::TcpListener::bind((ip, media)).await.is_err() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

#[tokio::test]
async fn rtsp_control_and_realtime_datagrams() {
    for kind in [96, 103] {
        timeout(Duration::from_secs(5), exchange(kind))
            .await
            .expect("RTSP timing callbacks");
    }
}
