use anyhow::{Context, Result, bail};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

pub struct GrayProxy {
    pub width: usize,
    pub height: usize,
    pub fps: f64,
    pub frames: Vec<u8>,
}

impl GrayProxy {
    pub fn frame_count(&self) -> usize {
        self.frames
            .len()
            .checked_div(self.width * self.height)
            .unwrap_or(0)
    }

    pub fn frame(&self, index: usize) -> &[u8] {
        let size = self.width * self.height;
        &self.frames[index * size..(index + 1) * size]
    }
}

fn run_ffmpeg_capture(args: &[String]) -> Result<Vec<u8>> {
    let mut child = Command::new("ffmpeg")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting ffmpeg (is it installed?)")?;
    let mut stdout = Vec::new();
    let mut out_pipe = child.stdout.take().unwrap();
    let err_pipe = child.stderr.take().unwrap();
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut pipe = err_pipe;
        let _ = pipe.read_to_end(&mut buf);
        buf
    });
    out_pipe.read_to_end(&mut stdout)?;
    let status = child.wait()?;
    let stderr = err_handle.join().unwrap_or_default();
    if !status.success() {
        bail!("ffmpeg failed: {}", String::from_utf8_lossy(&stderr).trim());
    }
    Ok(stdout)
}

pub fn decode_gray_proxy(
    path: &Path,
    fps: Option<u32>,
    width: u32,
    height: u32,
    scale_flags: &str,
) -> Result<GrayProxy> {
    let mut args: Vec<String> = vec!["-v".into(), "error".into(), "-i".into()];
    args.push(path.to_string_lossy().into_owned());
    args.push("-an".into());
    let mut filters = Vec::new();
    if let Some(fps) = fps {
        filters.push(format!("fps={fps}"));
    }
    filters.push(format!(
        "scale={width}:{height}:force_original_aspect_ratio=decrease:flags={scale_flags}"
    ));
    filters.push(format!("pad={width}:{height}:(ow-iw)/2:(oh-ih)/2:black"));
    filters.push("format=gray".into());
    if fps.is_none() {
        args.push("-frames:v".into());
        args.push("1".into());
    }
    args.push("-vf".into());
    args.push(filters.join(","));
    args.push("-f".into());
    args.push("rawvideo".into());
    args.push("-".into());
    let bytes = run_ffmpeg_capture(&args)?;
    let frame_size = (width * height) as usize;
    let usable = bytes.len() / frame_size * frame_size;
    Ok(GrayProxy {
        width: width as usize,
        height: height as usize,
        fps: fps.unwrap_or(1) as f64,
        frames: bytes[..usable].to_vec(),
    })
}

pub fn decode_gray_keyframes(
    path: &Path,
    max_frames: usize,
    width: u32,
    height: u32,
    scale_flags: &str,
) -> Result<GrayProxy> {
    let args: Vec<String> = vec![
        "-v".into(),
        "error".into(),
        "-skip_frame".into(),
        "nokey".into(),
        "-i".into(),
        path.to_string_lossy().into_owned(),
        "-an".into(),
        "-vf".into(),
        format!(
            "fps=1,scale={width}:{height}:force_original_aspect_ratio=decrease:flags={scale_flags},pad={width}:{height}:(ow-iw)/2:(oh-ih)/2:black,format=gray"
        ),
        "-frames:v".into(),
        max_frames.to_string(),
        "-f".into(),
        "rawvideo".into(),
        "-".into(),
    ];
    let bytes = run_ffmpeg_capture(&args)?;
    let frame_size = (width * height) as usize;
    let usable = bytes.len() / frame_size * frame_size;
    if usable == 0 {
        bail!("no keyframes decoded for {}", path.display());
    }
    Ok(GrayProxy {
        width: width as usize,
        height: height as usize,
        fps: 1.0,
        frames: bytes[..usable].to_vec(),
    })
}

pub fn decode_gray_samples(
    path: &Path,
    timestamps: &[f64],
    width: u32,
    height: u32,
    scale_flags: &str,
) -> Result<GrayProxy> {
    if timestamps.is_empty() {
        bail!("at least one sample timestamp is required");
    }
    let mut args: Vec<String> = vec!["-v".into(), "error".into()];
    for timestamp in timestamps {
        args.extend([
            "-ss".into(),
            format!("{:.3}", timestamp.max(0.0)),
            "-i".into(),
            path.to_string_lossy().into_owned(),
        ]);
    }
    args.push("-an".into());
    let mut filters = Vec::new();
    for index in 0..timestamps.len() {
        filters.push(format!(
            "[{index}:v]trim=end_frame=1,scale={width}:{height}:force_original_aspect_ratio=decrease:flags={scale_flags},pad={width}:{height}:(ow-iw)/2:(oh-ih)/2:black,setsar=1[v{index}]"
        ));
    }
    let inputs = (0..timestamps.len())
        .map(|index| format!("[v{index}]"))
        .collect::<String>();
    filters.push(format!(
        "{inputs}concat=n={}:v=1:a=0,format=gray",
        timestamps.len()
    ));
    args.extend([
        "-filter_complex".into(),
        filters.join(";"),
        "-frames:v".into(),
        timestamps.len().to_string(),
        "-f".into(),
        "rawvideo".into(),
        "-".into(),
    ]);
    let bytes = run_ffmpeg_capture(&args)?;
    let frame_size = (width * height) as usize;
    let usable = bytes.len() / frame_size * frame_size;
    if usable == 0 {
        bail!("no sample frames decoded for {}", path.display());
    }
    Ok(GrayProxy {
        width: width as usize,
        height: height as usize,
        fps: 1.0,
        frames: bytes[..usable].to_vec(),
    })
}

pub fn decode_pcm_mono(path: &Path, sample_rate: u32) -> Result<Vec<f32>> {
    let args: Vec<String> = vec![
        "-v".into(),
        "error".into(),
        "-i".into(),
        path.to_string_lossy().into_owned(),
        "-vn".into(),
        "-ac".into(),
        "1".into(),
        "-ar".into(),
        sample_rate.to_string(),
        "-f".into(),
        "f32le".into(),
        "-".into(),
    ];
    let bytes = run_ffmpeg_capture(&args)?;
    let samples: Vec<f32> = bytes
        .chunks(4)
        .filter(|chunk| chunk.len() == 4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    Ok(samples)
}
