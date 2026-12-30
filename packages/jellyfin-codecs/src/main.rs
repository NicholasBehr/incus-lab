//! Build synthetic fixtures once. Probe the actual render device on every boot.
use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, Write},
    path::Path,
    process::{Command, Stdio},
};

type Features = BTreeSet<String>;
const NODE: &str = "/dev/dri/renderD128";
const BASELINE: &str = "baseline";
const DECODE: &[(&str, &str, &str)] = &[
    ("h264", "libx264", "yuv420p"),
    ("mpeg2", "mpeg2video", "yuv420p"),
    ("hevc", "libx265", "yuv420p"),
    ("hevc10", "libx265", "yuv420p10le"),
    ("hevc444", "libx265", "yuv444p"),
    ("hevc422-10", "libx265", "yuv422p10le"),
    ("hevc444-10", "libx265", "yuv444p10le"),
    ("hevc12", "libx265", "yuv420p12le"),
    ("hevc422-12", "libx265", "yuv422p12le"),
    ("hevc444-12", "libx265", "yuv444p12le"),
    ("vp8", "libvpx", "yuv420p"),
    ("vp9", "libvpx-vp9", "yuv420p"),
    ("vp9-10", "libvpx-vp9", "yuv420p10le"),
    ("av1", "libaom-av1", "yuv420p"),
    ("av1-10", "libaom-av1", "yuv420p10le"),
];
const HDR: &str = "pools=none:frame-threads=1:log-level=error:hdr10=1:repeat-headers=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400";

fn fixtures() -> io::Result<()> {
    for &(name, encoder, format) in DECODE {
        let mut ff = Command::new("ffmpeg");
        ff.args([
            "-v",
            "error",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=24",
            "-frames:v",
            "12",
            "-threads",
            "1",
            "-pix_fmt",
            format,
            "-c:v",
            encoder,
        ]);
        match encoder {
            "libx265" => ff.args([
                "-preset",
                "ultrafast",
                "-x265-params",
                if name == "hevc10" {
                    HDR
                } else {
                    "pools=none:frame-threads=1:log-level=error"
                },
            ]),
            "libaom-av1" => ff.args(["-cpu-used", "8", "-usage", "realtime"]),
            "libvpx" | "libvpx-vp9" => ff.args(["-cpu-used", "6", "-deadline", "realtime"]),
            _ => &mut ff,
        };
        if !ff
            .args([
                "-fflags",
                "+bitexact",
                "-flags:v",
                "+bitexact",
                "-f",
                "matroska",
                name,
            ])
            .status()?
            .success()
        {
            return Err(io::Error::other(format!("cannot generate {name}")));
        }
    }
    // VC-1 Advanced Profile, 128x128 gray I-frames. Each group of four
    // macroblocks has zero AC and DC differences.
    let mut vc1 = fs::File::create_new("vc1")?;
    vc1.write_all(b"\x00\x00\x01\x0f\xcb\xfe\x03\xf0\x3f\x08\x80\x00\x00\x01\x0e\x44\x00\x80")?;
    for _ in 0..12 {
        vc1.write_all(b"\x00\x00\x01\x0d\xd5\x00")?;
        for _ in 0..16 {
            vc1.write_all(b"\x5e\x17\x85\xe1\x78")?;
        }
        vc1.write_all(&[0x40])?;
    }
    Ok(())
}

fn check_device() -> io::Result<()> {
    if Path::new(NODE).try_exists()? {
        return Ok(());
    }
    // Only the GPU-less offline CI fixture may omit the device.
    let identity = Command::new("/run/current-system/sw/bin/guest-state")
        .arg("identity")
        .output()?;
    let mut jq = Command::new("jq")
        .args(["-e", ".project == \"test\""])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    jq.stdin.take().unwrap().write_all(&identity.stdout)?;
    if !jq.wait()?.success() || !identity.status.success() || Path::new(BASELINE).try_exists()? {
        return Err(io::Error::other("required Intel render device missing"));
    }
    Ok(())
}

fn exercise(found: &mut Features, name: &str, args: &[&str]) -> io::Result<()> {
    let result = Command::new("timeout")
        .args([
            "-k",
            "2",
            "15",
            "ffmpeg",
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-init_hw_device",
            "vaapi=va:/dev/dri/renderD128,driver=iHD",
            "-init_hw_device",
            "qsv=qs@va",
            "-filter_hw_device",
            "qs",
        ])
        .args(args)
        .args(["-progress", "pipe:1", "-f", "null", "-"])
        .output()?;
    if result.status.success()
        && String::from_utf8_lossy(&result.stdout)
            .lines()
            .any(|line| line == "frame=12")
    {
        found.insert(name.to_owned());
    } else {
        eprintln!(
            "{name} unavailable: {}",
            String::from_utf8_lossy(&result.stderr)
                .lines()
                .next()
                .unwrap_or("incomplete stream")
        );
    }
    Ok(())
}

fn probe(clips: &Path) -> io::Result<Features> {
    let mut found = Features::new();
    for name in DECODE.iter().map(|x| x.0).chain(["vc1"]) {
        let path = clips.join(name);
        fs::metadata(&path)?;
        let mut args = vec!["-hwaccel", "vaapi", "-hwaccel_output_format", "vaapi"];
        if name == "vc1" {
            args.extend(["-f", "vc1"]);
        }
        args.extend([
            "-i",
            path.to_str().unwrap(),
            "-vf",
            "scale_vaapi=format=nv12,hwdownload,format=nv12",
        ]);
        exercise(&mut found, name, &args)?;
    }
    for codec in ["h264", "hevc", "av1"] {
        let encoder = format!("{codec}_qsv");
        for low in [false, true] {
            if low && codec == "av1" {
                continue;
            }
            let mut args = vec![
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x360:rate=24",
                "-vf",
                "format=nv12,hwupload=extra_hw_frames=32",
                "-frames:v",
                "12",
                "-c:v",
                &encoder,
                "-b:v",
                "1200k",
                "-maxrate",
                "1400k",
                "-bufsize",
                "2800k",
            ];
            let prefix = if low {
                args.extend(["-low_power", "1"]);
                "low-power"
            } else {
                "encode"
            };
            exercise(&mut found, &format!("{prefix}-{codec}"), &args)?;
        }
    }
    if found.contains("hevc10") {
        let input = clips.join("hevc10");
        for (name,filter) in [
            ("hdr-opencl","hwmap=derive_device=opencl:mode=read,tonemap_opencl=format=nv12:p=bt709:t=bt709:m=bt709:tonemap=bt2390:peak=100:desat=0,hwmap=derive_device=qsv:mode=write:reverse=1:extra_hw_frames=16,format=qsv"),
            ("hdr-vpp","tonemap_vaapi=format=nv12:p=bt709:t=bt709:m=bt709,hwmap=derive_device=qsv,format=qsv")
        ] {
            let mut args=Vec::new();
            if name=="hdr-opencl" {args.extend(["-init_hw_device","opencl=ocl@va"]);}
            args.extend(["-hwaccel","vaapi","-hwaccel_output_format","vaapi","-i",input.to_str().unwrap(),"-vf",filter,"-c:v","h264_qsv","-b:v","1M"]);
            if found.contains("low-power-h264") {args.extend(["-low_power","1"]);}
            exercise(&mut found,name,&args)?;
        }
    }
    Ok(found)
}

fn encoding(features: &Features) -> String {
    let has = |key: &str| features.contains(key);
    let all = |keys: &[&str]| keys.iter().all(|s| has(s));
    let mut xml = String::from("<EncodingOptions>\n");
    let hw = if has("encode-h264") { "qsv" } else { "none" };
    xml.push_str(&format!("<HardwareAccelerationType>{hw}</HardwareAccelerationType>\n<QsvDevice>{NODE}</QsvDevice>\n"));
    for (key, on) in [
        ("EnableThrottling", true),
        ("EnableHardwareEncoding", has("encode-h264")),
        ("AllowHevcEncoding", has("encode-hevc")),
        ("AllowAv1Encoding", has("encode-av1")),
        ("EnableIntelLowPowerH264HwEncoder", has("low-power-h264")),
        ("EnableIntelLowPowerHevcHwEncoder", has("low-power-hevc")),
        ("EnableTonemapping", has("hdr-opencl")),
        ("EnableVppTonemapping", has("hdr-vpp")),
        ("EnableDecodingColorDepth10Hevc", has("hevc10")),
        ("EnableDecodingColorDepth10Vp9", has("vp9-10")),
        (
            "EnableDecodingColorDepth10HevcRext",
            all(&["hevc444", "hevc422-10", "hevc444-10"]),
        ),
        (
            "EnableDecodingColorDepth12HevcRext",
            all(&["hevc12", "hevc422-12", "hevc444-12"]),
        ),
    ] {
        xml.push_str(&format!("<{key}>{on}</{key}>\n"));
    }
    xml.push_str("<HardwareDecodingCodecs>\n");
    for name in ["h264", "hevc", "mpeg2", "vc1", "vp8", "vp9", "av1"] {
        if has(name) && (name != "av1" || has("av1-10")) {
            xml.push_str(&format!("<string>{name}</string>\n"));
        }
    }
    xml.push_str("</HardwareDecodingCodecs>\n</EncodingOptions>\n");
    xml
}

fn compare(previous: &Features, current: &Features) -> io::Result<()> {
    let lost: Vec<_> = previous.difference(current).collect();
    if !lost.is_empty() {
        return Err(io::Error::other(format!(
            "hardware regression: lost {lost:?}"
        )));
    }
    if !current.contains("encode-h264") || !current.contains("h264") {
        return Err(io::Error::other(
            "Intel H.264 decode and encode are required",
        ));
    }
    Ok(())
}

fn publish(name: &str, content: &str) -> io::Result<()> {
    let next = format!("{name}.next");
    let mut file = fs::File::create(&next)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    fs::rename(next, name)?;
    fs::File::open(".")?.sync_all()
}

fn run(clips: &Path) -> io::Result<()> {
    if !Path::new(NODE).try_exists()? {
        if Path::new(BASELINE).try_exists()? {
            return Err(io::Error::other("missing GPU with recorded baseline"));
        }
        return publish("encoding.xml", &encoding(&Features::new()));
    }
    let previous = match fs::read_to_string(BASELINE) {
        Ok(text) if text.lines().any(|x| x == "encode-h264") => {
            text.lines().map(String::from).collect()
        }
        Ok(_) => return Err(io::Error::other("invalid hardware baseline")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Features::new(),
        Err(e) => return Err(e),
    };
    let current = probe(clips)?;
    let report = current.iter().map(|s| format!("{s}\n")).collect::<String>();
    println!("Verified {current:?}");
    publish("latest", &report)?;
    compare(&previous, &current)?;
    publish("encoding.xml", &encoding(&current))?;
    if previous != current {
        publish(BASELINE, &report)?;
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [arg] if arg == "fixtures" => fixtures(),
        [arg] if arg == "check-device" => check_device(),
        [arg, path] if arg == "probe" => run(Path::new(path)),
        _ => Err(io::Error::other(
            "expected fixtures, check-device or probe CLIPS",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gains_are_enabled_but_losses_fail() {
        let mut f: Features = ["h264", "encode-h264"].map(String::from).into();
        let before = f.clone();
        assert!(!encoding(&f).contains("<string>av1</string>"));
        f.extend(
            [
                "av1",
                "av1-10",
                "low-power-h264",
                "hdr-opencl",
                "encode-av1",
            ]
            .map(String::from),
        );
        compare(&before, &f).unwrap();
        assert!(compare(&f, &before).is_err());
        let xml = encoding(&f);
        assert!(xml.contains("<string>av1</string>"));
        assert!(xml.contains("<AllowAv1Encoding>true"));
        assert!(xml.contains("<EnableTonemapping>true"));
        assert!(xml.contains("<EnableIntelLowPowerH264HwEncoder>true"));
        assert!(xml.contains("<EnableIntelLowPowerHevcHwEncoder>false"));
    }
    #[test]
    fn partial_profiles_stay_disabled() {
        let f: Features = ["hevc422-12", "hevc12", "av1"].map(String::from).into();
        let xml = encoding(&f);
        assert!(!xml.contains("<string>av1</string>"));
        assert!(xml.contains("<EnableDecodingColorDepth12HevcRext>false"));
        assert!(compare(&Features::new(), &f).is_err());
    }
}
