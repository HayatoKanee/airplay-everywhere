use super::*;
use shairplay::{AudioCodec, AudioFormat, AudioHandler};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UdpSocket};
use tokio::time::timeout;

fn format(channels: u8) -> AudioFormat {
    AudioFormat {
        codec: AudioCodec::Pcm,
        sample_rate: 8000,
        channels,
        bits: 32,
    }
}

#[test]
fn room_fits_both_service_labels() {
    assert_eq!(room_name("  餐厅  ").unwrap(), "餐厅");
    assert!(room_name("   ").is_err());
    assert!(room_name("a\nb").is_err());
    assert!(room_name(&"é".repeat(25)).is_ok());
    assert!(room_name(&"é".repeat(26)).is_err());
}

#[test]
fn ambiguous_or_disconnected_network_never_falls_back_to_all_interfaces() {
    let wired = Ipv4Addr::new(192, 168, 1, 8);
    let wifi = Ipv4Addr::new(10, 0, 0, 2);
    let lan = [(wired, "eth".to_owned()), (wifi, "wifi".to_owned())];
    assert_eq!(select(&lan[..1], None).unwrap(), wired);
    assert_eq!(select(&lan, Some(wifi)).unwrap(), wifi);
    assert!(select(&lan[..1], Some(wifi)).is_err());
    assert!(select(&lan, None).is_err());
    assert!(select(&[], None).is_err());
    assert!(select(&lan, Some(Ipv4Addr::UNSPECIFIED)).is_err());
}

#[test]
fn volume_and_format_conversion() {
    let (speaker, mut renderer) = audio::pipeline(8000);
    let handler = Handler(speaker);
    let mut session = handler.audio_init(format(1));
    session.audio_process(&[0.75; 400]);
    let mut dst = [1i16; 4];
    renderer.render(&mut dst, 4);
    assert_eq!(dst, [24576, 24576, 0, 0]);
    handler.on_volume(-20.0);
    let mut mono = [0.0f32; 1];
    renderer.render(&mut mono, 1);
    assert!((mono[0] - 0.075).abs() < 1e-6);
    handler.on_volume(-144.0);
    renderer.render(&mut dst, 2);
    assert_eq!(dst, [0; 4]);
    handler.on_volume(f32::NAN);
    renderer.render(&mut dst, 2);
    assert_eq!(dst, [0; 4]);
}

#[test]
fn flush_and_late_old_packets_cannot_replace_new_audio() {
    let (speaker, mut renderer) = audio::pipeline(8000);
    let handler = Handler(speaker);
    let mut old = handler.audio_init(format(2));
    old.audio_process(&[0.8; 800]);
    let mut new = handler.audio_init(format(2));
    new.audio_process(&[0.4; 800]);
    new.audio_flush();
    new.audio_process(&[0.2; 800]);
    old.audio_flush();
    old.audio_process(&[0.6; 800]);
    let mut dst = [1.0f32; 802];
    renderer.render(&mut dst, 2);
    assert_eq!(dst[..800], [0.2; 800]);
    assert_eq!(dst[800..], [0.0; 2]);
}

#[test]
fn prefill_underrun_overflow_and_bad_input() {
    let (speaker, mut renderer) = audio::pipeline(8000);
    let handler = Handler(speaker);
    let mut session = handler.audio_init(format(2));
    let mut dst = [1.0f32; 2];
    session.audio_process(&[0.9; 8002]);
    session.audio_process(&[0.9; 3]);
    session.audio_process(&[2.0, f32::NAN]);
    renderer.render(&mut dst, 2);
    assert_eq!(dst, [0.0; 2]);
    session.audio_process(&[0.25; 798]);
    renderer.render(&mut dst, 2);
    assert_eq!(dst, [1.0, 0.0]);
    let mut mono = [1.0f32; 400];
    renderer.render(&mut mono, 1);
    assert_eq!(mono[398..], [0.25, 0.0]);
    session.audio_process(&[0.5; 2]);
    renderer.render(&mut dst, 2);
    assert_eq!(dst, [0.0; 2]);
}

#[test]
fn service_profiles_share_the_same_speaker_id() {
    let id = [0x02, 0x55, 0xaa, 0x44, 0x55, 0x66];
    for classic in [true, false] {
        let (speaker, _) = audio::pipeline(44100);
        let server = receiver("Den", Ipv4Addr::LOCALHOST, classic, speaker, id).unwrap();
        let info = server.service_info();
        assert_eq!(info.raop_name, "0255AA445566@Den");
        assert!(
            info.airplay_txt
                .iter()
                .any(|(k, v)| k == "deviceid" && v.eq_ignore_ascii_case("02:55:aa:44:55:66"))
        );
        assert!(!info.raop_txt.is_empty());
        assert_eq!(
            info.airplay_txt.iter().any(|(key, _)| key == "pi"),
            !classic
        );
        if classic {
            assert!(info.raop_txt.iter().any(|(k, v)| k == "et" && v == "0,1"));
        } else {
            assert_eq!(info.airplay_name, "Den");
        }
    }
}

async fn request(
    client: &mut BufReader<TcpStream>,
    method: &str,
    seq: u8,
    headers: &str,
    body: &str,
) -> String {
    let message = format!(
        "{method} rtsp://127.0.0.1/audio RTSP/1.0\r\nCSeq: {seq}\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    client
        .get_mut()
        .write_all(message.as_bytes())
        .await
        .unwrap();
    let mut response = String::new();
    while !response.ends_with("\r\n\r\n") {
        assert_ne!(client.read_line(&mut response).await.unwrap(), 0);
    }
    assert!(response.starts_with("RTSP/1.0 200"), "{method} {response}");
    response
}

#[test]
fn startup_round_trips_room_and_interface() {
    let opts = Options::try_parse_from([
        "airplay",
        "install",
        "--classic",
        "--bind",
        "192.168.4.8",
        "--name",
        "小客厅 1",
    ])
    .unwrap();
    let login =
        Options::try_parse_from(std::iter::once("airplay".to_string()).chain(opts.login_args()))
            .unwrap();
    assert!(login.retry && login.classic && login.action.is_none());
    assert_eq!(login.name, opts.name);
    assert_eq!(login.bind, opts.bind);
}

/// Exercise the network decoder and the renderer without a sound device.
async fn stream_stereo(rate: u32) {
    let ip = Ipv4Addr::LOCALHOST;
    let (speaker, mut renderer) = audio::pipeline(rate);
    let mut server = receiver("Loopback", ip, true, speaker, [2, 0, 1, 2, 3, 4]).unwrap();
    server.start().await.unwrap();
    let mut control = BufReader::new(
        TcpStream::connect((ip, server.service_info().port))
            .await
            .unwrap(),
    );
    request(&mut control, "OPTIONS", 1, "", "").await;
    let sdp = concat!(
        "v=0\r\no=- 5 1 IN IP4 127.0.0.1\r\ns=Stereo\r\n",
        "c=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio 0 RTP/AVP 96\r\n",
        "a=rtpmap:96 L16/44100/2\r\n"
    );
    request(
        &mut control,
        "ANNOUNCE",
        2,
        "Content-Type: application/sdp\r\n",
        sdp,
    )
    .await;
    let setup = request(
        &mut control,
        "SETUP",
        3,
        "Transport: RTP/AVP/UDP;unicast;mode=record;control_port=0;timing_port=0\r\n",
        "",
    )
    .await;
    let port: u16 = setup
        .split_once("server_port=")
        .unwrap()
        .1
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .unwrap()
        .parse()
        .unwrap();
    request(&mut control, "RECORD", 4, "", "").await;
    let sender = UdpSocket::bind((ip, 0)).await.unwrap();
    for seq in 1..=12u16 {
        let mut packet = vec![0x80, 96];
        packet.extend(seq.to_be_bytes());
        packet.extend((u32::from(seq) * 256).to_be_bytes());
        packet.extend(42u32.to_be_bytes());
        packet.extend([0x40, 0, 0xe0, 0].repeat(256));
        sender.send_to(&packet, (ip, port)).await.unwrap();
        sleep(Duration::from_millis(2)).await;
    }
    let mut dst = [0.0f32; 1024];
    while dst[512] == 0.0 {
        sleep(Duration::from_millis(5)).await;
        renderer.render(&mut dst, 2);
    }
    let frames = dst.as_chunks::<2>().0;
    if rate == 44100 {
        assert!(frames.iter().all(|f| *f == [0.5, -0.25]));
    } else {
        // Exclude the initial sinc filter warm-up.
        for [l, r] in &frames[128..] {
            assert!((l - 0.5).abs() < 0.001 && (r + 0.25).abs() < 0.001);
        }
    }
    request(&mut control, "TEARDOWN", 5, "", "").await;
    server.stop().await;
}

#[tokio::test]
async fn loopback_stereo_pcm() {
    timeout(Duration::from_secs(8), stream_stereo(44100))
        .await
        .expect("loopback audio timeout");
}

#[tokio::test]
async fn loopback_resamples_to_48_khz() {
    timeout(Duration::from_secs(8), stream_stereo(48000))
        .await
        .expect("loopback conversion timeout");
}

#[test]
fn login_can_follow_a_named_adapter_without_pinning_dhcp() {
    let options =
        Options::try_parse_from(["airplay", "install", "--interface", "以太网 2"]).unwrap();
    let from_login =
        Options::try_parse_from(std::iter::once("airplay".to_owned()).chain(options.login_args()))
            .unwrap();
    assert_eq!(from_login.interface.as_deref(), Some("以太网 2"));
    assert_eq!(from_login.bind, None);
    assert!(
        Options::try_parse_from(["airplay", "--interface", "eth0", "--bind", "10.0.0.1"]).is_err()
    );
    assert!(Options::try_parse_from(["airplay", "--interface", "eth0\n"]).is_err());
}

#[cfg(airplay_timed)]
#[tokio::test]
async fn airplay_volume_readback_round_trips_over_rtsp() {
    use tokio::io::AsyncReadExt;
    timeout(Duration::from_secs(6), async {
        let ip = Ipv4Addr::LOCALHOST;
        let (speaker, _) = audio::pipeline(48_000);
        let handler = Handler(speaker.clone());
        handler.on_volume(-18.);
        let mut server = receiver("Volume", ip, false, speaker, [2, 1, 2, 3, 4, 5]).unwrap();
        server.start().await.unwrap();
        let addr = (ip, server.service_info().port);
        let header = "Content-Type: text/parameters\r\n";
        for (change, expected) in [
            ("", -18.0f32),
            ("progress: 10/15/20\r\nvolume:-12.5\r\n", -12.5),
            ("volume: NaN\r\n", -12.5),
            ("volume: -144\r\n", -144.0),
            ("volume: 4.5\r\n", 0.0),
        ] {
            let mut c = BufReader::new(TcpStream::connect(addr).await.unwrap());
            if !change.is_empty() {
                request(&mut c, "SET_PARAMETER", 1, header, change).await;
            }
            let headers = request(&mut c, "GET_PARAMETER", 2, header, "volume\r\n").await;
            let len = headers
                .lines()
                .find_map(|s| s.strip_prefix("Content-Length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut buf = vec![0u8; len];
            c.read_exact(&mut buf).await.unwrap();
            assert_eq!(
                String::from_utf8(buf).unwrap(),
                format!("volume: {expected:.6}\r\n")
            );
            assert_eq!(handler.volume_db(), expected);
        }
        server.stop().await;
    })
    .await
    .unwrap()
}
