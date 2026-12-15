//! 容器级关键帧索引:MP4 stss 与 MKV Cues。

use std::io::{Read, Seek, SeekFrom};

// ───────────────────────── MP4 ─────────────────────────

/// 解析 MP4 的 stss/stts 得到关键帧(同步样本)时间列表(秒)。
/// 无 stss 表示全部样本均可随机访问,返回 None;解析失败也返回 None 走原定位流程。
pub fn mp4_keyframe_times<R: Read + Seek>(reader: R, size: u64) -> Option<Vec<f64>> {
    let mp4 = mp4::Mp4Reader::read_header(reader, size).ok()?;
    let track = mp4
        .tracks()
        .values()
        .find(|track| matches!(track.track_type(), Ok(mp4::TrackType::Video)))?;
    let stbl = &track.trak.mdia.minf.stbl;
    let stss = stbl.stss.as_ref()?;
    if stss.entries.is_empty() {
        return None;
    }
    let timescale = track.trak.mdia.mdhd.timescale;
    if timescale == 0 {
        return None;
    }
    let mut sync_iter = stss.entries.iter().copied().peekable();
    let mut sample_idx = 0u32;
    let mut ticks = 0u64;
    let mut times = Vec::new();
    for entry in &stbl.stts.entries {
        for _ in 0..entry.sample_count {
            sample_idx += 1;
            if sync_iter.peek() == Some(&sample_idx) {
                sync_iter.next();
                let secs = ticks as f64 / timescale as f64;
                if times.last().is_none_or(|last| secs > *last + 1e-6) {
                    times.push(secs);
                }
            }
            ticks += u64::from(entry.sample_delta);
        }
    }
    (!times.is_empty()).then_some(times)
}

// ───────────────────────── MKV / WebM ─────────────────────────

const ID_SEGMENT: u64 = 0x1853_8067;
const ID_SEEK_HEAD: u64 = 0x114D_9B74;
const ID_INFO: u64 = 0x1549_A966;
const ID_CLUSTER: u64 = 0x1F43_B675;
const ID_CUES: u64 = 0x1C53_BB6B;
const ID_TRACKS: u64 = 0x1654_AE6B;
const ID_TIMESTAMP_SCALE: u64 = 0x2AD7_B1;

const ID_SEEK: u64 = 0x4DBB;
const ID_SEEK_ID: u64 = 0x53AB;
const ID_SEEK_POSITION: u64 = 0x53AC;

const ID_CUE_POINT: u64 = 0xBB;
const ID_CUE_TIME: u64 = 0xB3;

fn read_vint_id<R: Read>(r: &mut R) -> std::io::Result<Option<u64>> {
    let mut first = [0u8; 1];
    if r.read(&mut first)? == 0 {
        return Ok(None);
    }
    let b = first[0];
    if b == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid EBML id",
        ));
    }
    let len = b.leading_zeros() as usize + 1;
    if len > 4 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "EBML id too long",
        ));
    }
    let mut value = b as u64;
    for _ in 1..len {
        let mut byte = [0u8; 1];
        r.read_exact(&mut byte)?;
        value = (value << 8) | byte[0] as u64;
    }
    Ok(Some(value))
}

/// 读取 EBML size;返回 None 表示未知长度(全 1)。
fn read_vint_size<R: Read>(r: &mut R) -> std::io::Result<Option<u64>> {
    let mut first = [0u8; 1];
    r.read_exact(&mut first)?;
    let b = first[0];
    if b == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid EBML size",
        ));
    }
    let len = b.leading_zeros() as usize + 1;
    if len > 8 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "EBML size too long",
        ));
    }
    let mask = (0xFFu16 >> len) as u8;
    let mut value = (b & mask) as u64;
    let mut all_ones = (b & mask) == mask;
    for _ in 1..len {
        let mut byte = [0u8; 1];
        r.read_exact(&mut byte)?;
        value = (value << 8) | byte[0] as u64;
        if byte[0] != 0xFF {
            all_ones = false;
        }
    }
    if all_ones {
        Ok(None)
    } else {
        Ok(Some(value))
    }
}

fn read_element_header<R: Read>(r: &mut R) -> std::io::Result<Option<(u64, Option<u64>)>> {
    let Some(id) = read_vint_id(r)? else {
        return Ok(None);
    };
    let size = read_vint_size(r)?;
    Ok(Some((id, size)))
}

fn read_header_slice(data: &[u8], pos: usize) -> Option<(u64, usize, usize)> {
    let b = *data.get(pos)?;
    if b == 0 {
        return None;
    }
    let id_len = b.leading_zeros() as usize + 1;
    if id_len > 4 || pos + id_len > data.len() {
        return None;
    }
    let mut id = b as u64;
    for i in 1..id_len {
        id = (id << 8) | data[pos + i] as u64;
    }
    let size_pos = pos + id_len;
    let b = *data.get(size_pos)?;
    if b == 0 {
        return None;
    }
    let size_len = b.leading_zeros() as usize + 1;
    if size_len > 8 || size_pos + size_len > data.len() {
        return None;
    }
    let mask = (0xFFu16 >> size_len) as u8;
    let mut size = (b & mask) as u64;
    for i in 1..size_len {
        size = (size << 8) | data[size_pos + i] as u64;
    }
    let header_len = id_len + size_len;
    let size = usize::try_from(size).ok()?;
    if pos + header_len + size > data.len() {
        return None;
    }
    Some((id, pos + header_len, size))
}

fn read_uint(data: &[u8]) -> u64 {
    data.iter().fold(0u64, |acc, &b| (acc << 8) | b as u64)
}

fn parse_timestamp_scale(info: &[u8]) -> u64 {
    let mut pos = 0usize;
    while let Some((id, body, len)) = read_header_slice(info, pos) {
        if id == ID_TIMESTAMP_SCALE && len > 0 && len <= 8 {
            let scale = read_uint(&info[body..body + len]);
            if scale > 0 {
                return scale;
            }
        }
        pos = body + len;
    }
    1_000_000
}

fn parse_seek_head_cues(seek_head: &[u8], segment_data_start: u64) -> Option<u64> {
    let mut pos = 0usize;
    while let Some((id, body, len)) = read_header_slice(seek_head, pos) {
        if id == ID_SEEK {
            let seek = &seek_head[body..body + len];
            let mut inner = 0usize;
            let mut seek_id: Option<&[u8]> = None;
            let mut seek_pos: Option<u64> = None;
            while let Some((iid, ibody, ilen)) = read_header_slice(seek, inner) {
                match iid {
                    ID_SEEK_ID => seek_id = Some(&seek[ibody..ibody + ilen]),
                    ID_SEEK_POSITION => seek_pos = Some(read_uint(&seek[ibody..ibody + ilen])),
                    _ => {}
                }
                inner = ibody + ilen;
            }
            if matches!(seek_id, Some(id) if id == &[0x1C, 0x53, 0xBB, 0x6B][..]) {
                return seek_pos.map(|p| segment_data_start + p);
            }
        }
        pos = body + len;
    }
    None
}

fn parse_cue_times(data: &[u8], scale_ns: u64, out: &mut Vec<f64>) {
    let mut pos = 0usize;
    while let Some((id, body, len)) = read_header_slice(data, pos) {
        if id == ID_CUE_POINT {
            let point = &data[body..body + len];
            let mut inner = 0usize;
            let mut cue_time: Option<u64> = None;
            while let Some((iid, ibody, ilen)) = read_header_slice(point, inner) {
                if iid == ID_CUE_TIME && ilen > 0 && ilen <= 8 {
                    cue_time = Some(read_uint(&point[ibody..ibody + ilen]));
                }
                inner = ibody + ilen;
            }
            if let Some(ticks) = cue_time {
                let secs = ticks as f64 * scale_ns as f64 / 1_000_000_000.0;
                if out.last().is_none_or(|last| secs > *last + 1e-6) {
                    out.push(secs);
                }
            }
        }
        pos = body + len;
    }
}

fn skip_to<R: Read + Seek>(r: &mut R, pos: u64) -> Option<()> {
    r.seek(SeekFrom::Start(pos)).ok()?;
    Some(())
}

/// 解析 MKV 的 Cues 得到关键帧时间列表(秒)。无 Cues 或解析失败返回 None。
pub fn mkv_keyframe_times<R: Read + Seek>(mut r: R) -> Option<Vec<f64>> {
    // 跳过 EBML 头,定位 Segment。
    let mut segment_data_start = None;
    for _ in 0..8 {
        let (id, size) = read_element_header(&mut r).ok()??;
        if id == ID_SEGMENT {
            segment_data_start = Some(r.stream_position().ok()?);
            break;
        }
        let size = size?;
        let cur = r.stream_position().ok()?;
        skip_to(&mut r, cur.checked_add(size)?)?;
    }
    let segment_data_start = segment_data_start?;

    let mut cues_pos: Option<u64> = None;
    let mut timestamp_scale = 1_000_000u64;
    let mut cues_payload: Option<(u64, u64)> = None;

    // 顺序扫描 Segment 起始的元数据区:解析 SeekHead 定位 Cues,读取 Info 的时间刻度。
    for _ in 0..64 {
        let Some((id, size)) = read_element_header(&mut r).ok()? else {
            break;
        };
        let payload_pos = r.stream_position().ok()?;
        match id {
            ID_CUES => {
                let size = size?;
                cues_payload = Some((payload_pos, size));
                break;
            }
            ID_SEEK_HEAD => {
                let size = size?;
                if size == 0 || size > 4 * 1024 * 1024 {
                    return None;
                }
                let mut buf = vec![0u8; size as usize];
                r.read_exact(&mut buf).ok()?;
                if let Some(pos) = parse_seek_head_cues(&buf, segment_data_start) {
                    cues_pos = Some(pos);
                }
            }
            ID_INFO => {
                let size = size?;
                if size == 0 || size > 4 * 1024 * 1024 {
                    return None;
                }
                let mut buf = vec![0u8; size as usize];
                r.read_exact(&mut buf).ok()?;
                timestamp_scale = parse_timestamp_scale(&buf);
            }
            ID_TRACKS => {
                let size = size?;
                skip_to(&mut r, payload_pos.checked_add(size)?)?;
            }
            ID_CLUSTER => {
                if cues_pos.is_some() || cues_payload.is_some() {
                    break;
                }
                return None;
            }
            _ => {
                let size = size?;
                skip_to(&mut r, payload_pos.checked_add(size)?)?;
            }
        }
    }

    let (payload_pos, size) = if let Some(target) = cues_payload {
        target
    } else {
        let pos = cues_pos?;
        r.seek(SeekFrom::Start(pos)).ok()?;
        let (id, size) = read_element_header(&mut r).ok()??;
        if id != ID_CUES {
            return None;
        }
        (r.stream_position().ok()?, size?)
    };
    if size == 0 || size > 32 * 1024 * 1024 {
        return None;
    }
    r.seek(SeekFrom::Start(payload_pos)).ok()?;
    let mut payload = vec![0u8; size as usize];
    r.read_exact(&mut payload).ok()?;
    let mut times = Vec::new();
    parse_cue_times(&payload, timestamp_scale, &mut times);
    (!times.is_empty()).then_some(times)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_minimal_ebml_headers() {
        // CueTime (0xB3) = 1000
        let data = [0xB3, 0x82, 0x03, 0xE8];
        let (id, body, len) = read_header_slice(&data, 0).unwrap();
        assert_eq!(id, ID_CUE_TIME);
        assert_eq!(len, 2);
        assert_eq!(read_uint(&data[body..body + len]), 1000);
    }
}
