use std::path::Path;

use thiserror::Error;

use crate::audio::AudioBuffer;

/// 引擎错误。
#[derive(Debug, Error)]
pub enum EngineError {
    #[error("wav io error: {0}")]
    Wav(#[from] hound::Error),
}

/// WAV 位深 / 编码格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WavBitDepth {
    /// 16-bit 整数 PCM（默认，向后兼容）。
    #[default]
    Int16,
    /// 24-bit 整数 PCM（母带 / 分轨推荐）。
    Int24,
    /// 32-bit IEEE 浮点 WAV（不限幅削顶，不需加抖动）。
    Float32,
}

/// WAV 导出选项（位深与 TPDF 抖动）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WavOptions {
    /// 目标位深；默认 16-bit PCM。
    pub bit_depth: WavBitDepth,
    /// 是否对整数格式（16/24-bit）叠加确定性 TPDF 三角概率密度抖动（32-bit float 自动忽略）。
    pub dither: bool,
}

/// 把样本流写入任意实现 Write+Seek 的 `WavWriter`。
fn encode_wav<W: std::io::Write + std::io::Seek>(
    writer: &mut hound::WavWriter<W>,
    data: &[f32],
    options: WavOptions,
) -> Result<(), EngineError> {
    // 确定性 xorshift64（固定种子：同一缓冲同一选项永远逐位一致）。
    let mut prng: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next_unit = || -> f64 {
        prng ^= prng << 13;
        prng ^= prng >> 7;
        prng ^= prng << 17;
        (prng >> 11) as f64 / ((1u64 << 53) as f64)
    };
    let tpdf = |next: &mut dyn FnMut() -> f64| -> f64 { next() - next() };

    match options.bit_depth {
        WavBitDepth::Int16 => {
            const MAX_16: f64 = i16::MAX as f64;
            const MIN_16: f64 = i16::MIN as f64;
            for &s in data {
                let mut scaled = (s as f64).clamp(-1.0, 1.0) * MAX_16;
                if options.dither {
                    scaled += tpdf(&mut next_unit);
                }
                let q = scaled.round().clamp(MIN_16, MAX_16) as i16;
                writer.write_sample(q)?;
            }
        }
        WavBitDepth::Int24 => {
            const MAX_24: f64 = 8_388_607.0;
            const MIN_24: f64 = -8_388_608.0;
            for &s in data {
                let mut scaled = (s as f64).clamp(-1.0, 1.0) * MAX_24;
                if options.dither {
                    scaled += tpdf(&mut next_unit);
                }
                let q = scaled.round().clamp(MIN_24, MAX_24) as i32;
                writer.write_sample(q)?;
            }
        }
        WavBitDepth::Float32 => {
            for &s in data {
                writer.write_sample(if s.is_finite() { s } else { 0.0 })?;
            }
        }
    }
    Ok(())
}

fn spec_for(buffer: &AudioBuffer, sample_rate: u32, bit_depth: WavBitDepth) -> hound::WavSpec {
    let (bits_per_sample, sample_format) = match bit_depth {
        WavBitDepth::Int16 => (16, hound::SampleFormat::Int),
        WavBitDepth::Int24 => (24, hound::SampleFormat::Int),
        WavBitDepth::Float32 => (32, hound::SampleFormat::Float),
    };
    hound::WavSpec {
        channels: buffer.channels() as u16,
        sample_rate,
        bits_per_sample,
        sample_format,
    }
}

/// 把交错缓冲写成 16-bit PCM WAV。
pub fn write_wav(
    path: impl AsRef<Path>,
    buffer: &AudioBuffer,
    sample_rate: u32,
) -> Result<(), EngineError> {
    write_wav_with_options(path, buffer, sample_rate, WavOptions::default())
}

/// 按给定 [`WavOptions`] 把交错缓冲写成 WAV（支持 16/24-bit PCM 与 32-bit float 及 TPDF 抖动）。
pub fn write_wav_with_options(
    path: impl AsRef<Path>,
    buffer: &AudioBuffer,
    sample_rate: u32,
    options: WavOptions,
) -> Result<(), EngineError> {
    let spec = spec_for(buffer, sample_rate, options.bit_depth);
    let mut writer = hound::WavWriter::create(path, spec)?;
    encode_wav(&mut writer, buffer.data(), options)?;
    writer.finalize()?;
    Ok(())
}

/// 把交错缓冲编码为 16-bit PCM WAV 字节。
pub fn wav_bytes(buffer: &AudioBuffer, sample_rate: u32) -> Vec<u8> {
    wav_bytes_with_options(buffer, sample_rate, WavOptions::default())
}

/// 按给定 [`WavOptions`] 把交错缓冲编码为 WAV 字节。
pub fn wav_bytes_with_options(
    buffer: &AudioBuffer,
    sample_rate: u32,
    options: WavOptions,
) -> Vec<u8> {
    let spec = spec_for(buffer, sample_rate, options.bit_depth);
    let mut out = std::io::Cursor::new(Vec::new());
    {
        let mut writer = hound::WavWriter::new(&mut out, spec).expect("cursor never fails");
        encode_wav(&mut writer, buffer.data(), options).expect("cursor never fails");
        writer.finalize().expect("cursor never fails");
    }
    out.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::Engine;
    use crate::command::Command;
    use crate::event::{Actor, Event};
    use crate::model::Note;
    use crate::registry::PluginRegistry;
    use crate::render::{render, RenderOptions};

    /// 最小的 demo 工程：一条轨道 + 合成器 + 一个含单音的音符。
    fn demo() -> crate::model::Project {
        let mut e = Engine::new("wav-bytes");
        let ev = e.execute(
            Command::AddTrack {
                name: "Lead".into(),
            },
            Actor::Human,
        );
        let track = match ev[0] {
            Event::TrackAdded { id, .. } => id,
            _ => unreachable!(),
        };
        e.execute(
            Command::SetTrackInstrument {
                track,
                plugin_id: "builtin.synth".into(),
            },
            Actor::Human,
        );
        let ev = e.execute(
            Command::AddClip {
                track,
                start: 0.0,
                length: 1.0,
            },
            Actor::Human,
        );
        let clip = match ev[0] {
            Event::ClipAdded { clip, .. } => clip,
            _ => unreachable!(),
        };
        e.execute(
            Command::AddNote {
                track,
                clip,
                note: Note {
                    id: 0,
                    channel: None,
                    pressure: None,
                    pitch: 69,
                    start: 0.0,
                    duration: 0.5,
                    velocity: 100,
                    volume: 127,
                    offset: 0.0,
                    legato: false,
                    expr: crate::model::PitchExpression::NONE,
                    lyric: None,
                },
            },
            Actor::Human,
        );
        e.project().clone()
    }

    #[test]
    fn wav_bytes_starts_with_riff_and_exceeds_header() {
        let project = demo();
        let opts = RenderOptions {
            sample_rate: 44_100.0,
            tail_seconds: 0.1,
            settle_seconds: 0.0,
        };
        let buffer = render(&project, &PluginRegistry::with_builtins(), &opts);

        let bytes = wav_bytes(&buffer, 44_100);

        assert_eq!(
            &bytes[..4],
            b"RIFF",
            "wav bytes must start with the RIFF magic"
        );
        assert!(
            bytes.len() > 44,
            "wav bytes must be longer than the 44-byte header"
        );
    }

    #[test]
    fn wav_24bit_and_32f_headers_and_deterministic_tpdf_dither() {
        let mut buf = AudioBuffer::silence(2, 16);
        for (i, s) in buf.data_mut().iter_mut().enumerate() {
            *s = (i as f32 / 16.0 - 0.5) * 0.25;
        }
        // Overshoot sample to verify 32f preserves > 1.0 without clipping
        buf.data_mut()[0] = 1.25;

        let bytes24 = wav_bytes_with_options(
            &buf,
            48_000,
            WavOptions {
                bit_depth: WavBitDepth::Int24,
                dither: true,
            },
        );
        let bytes24_again = wav_bytes_with_options(
            &buf,
            48_000,
            WavOptions {
                bit_depth: WavBitDepth::Int24,
                dither: true,
            },
        );
        assert_eq!(bytes24, bytes24_again, "TPDF dither must be deterministic");
        let reader24 = hound::WavReader::new(std::io::Cursor::new(&bytes24)).unwrap();
        assert_eq!(reader24.spec().bits_per_sample, 24);
        assert_eq!(reader24.spec().sample_format, hound::SampleFormat::Int);

        let bytes32f = wav_bytes_with_options(
            &buf,
            48_000,
            WavOptions {
                bit_depth: WavBitDepth::Float32,
                dither: true, // ignored for 32f
            },
        );
        let mut reader32 = hound::WavReader::new(std::io::Cursor::new(&bytes32f)).unwrap();
        assert_eq!(reader32.spec().bits_per_sample, 32);
        assert_eq!(reader32.spec().sample_format, hound::SampleFormat::Float);
        let samples: Vec<f32> = reader32.samples::<f32>().map(Result::unwrap).collect();
        assert!((samples[0] - 1.25).abs() < 1e-6);
    }
}
