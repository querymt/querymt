//! Recognizing an audio file by its leading bytes.

/// The MIME type of `data` when it is an audio file llama.cpp's mtmd helper decodes (wav,
/// mp3 or flac), recognized by its leading bytes; `None` otherwise.
///
/// The formats are those of llama.cpp's `audio_helpers::is_audio_file`, with stricter mp3
/// rules, so that text is not taken for audio: an `ID3` tag needs a plausible ID3v2 header
/// (version 2 to 4 and a syncsafe size), and `FF FE`, the UTF-16LE byte order mark, is not
/// read as an MPEG frame sync. Like llama.cpp, nothing shorter than 12 bytes is audio.
pub fn audio_file_mime(data: &[u8]) -> Option<&'static str> {
    if data.len() < 12 {
        return None;
    }
    if data.starts_with(b"RIFF") && &data[8..12] == b"WAVE" {
        Some("audio/wav")
    } else if data.starts_with(b"fLaC") {
        Some("audio/flac")
    } else if is_id3v2_header(data) || is_mpeg_frame_sync(data) {
        Some("audio/mpeg")
    } else {
        None
    }
}

/// An ID3v2 tag header: `ID3`, a major version of 2 to 4, a revision and flags byte, and a
/// size of four syncsafe bytes (each below 0x80).
fn is_id3v2_header(data: &[u8]) -> bool {
    data.len() >= 10
        && data.starts_with(b"ID3")
        && (2..=4).contains(&data[3])
        && data[6..10].iter().all(|&byte| byte < 0x80)
}

/// An MPEG audio frame sync (11 set bits), except `FF FE`: the UTF-16LE byte order mark.
fn is_mpeg_frame_sync(data: &[u8]) -> bool {
    data.len() >= 2 && data[0] == 0xFF && data[1] & 0xE0 == 0xE0 && data[1] != 0xFE
}

#[cfg(test)]
mod tests {
    use super::audio_file_mime;

    fn padded(head: &[u8]) -> Vec<u8> {
        let mut data = head.to_vec();
        data.resize(64, 0);
        data
    }

    #[test]
    fn audio_files_are_recognized() {
        // RIFF size, then WAVE and the fmt chunk.
        assert_eq!(
            audio_file_mime(&padded(b"RIFF\x24\0\0\0WAVEfmt ")),
            Some("audio/wav")
        );
        assert_eq!(
            audio_file_mime(&padded(b"fLaC\0\0\0\x22")),
            Some("audio/flac")
        );
        // An ID3v2.4 tag of 0x0257 syncsafe bytes, as written by common encoders.
        assert_eq!(
            audio_file_mime(&padded(b"ID3\x04\x00\x00\x00\x00\x04\x57")),
            Some("audio/mpeg")
        );
        // A bare MPEG-1 Layer III frame (FF FB) and an MPEG-2 one (FF F3).
        assert_eq!(
            audio_file_mime(&padded(&[0xFF, 0xFB, 0x90, 0x64])),
            Some("audio/mpeg")
        );
        assert_eq!(
            audio_file_mime(&padded(&[0xFF, 0xF3, 0x48, 0xC4])),
            Some("audio/mpeg")
        );
    }

    /// Text is not audio: a note that starts with "ID3", or a UTF-16LE file with its BOM.
    #[test]
    fn text_is_not_taken_for_audio() {
        assert_eq!(
            audio_file_mime(b"ID3 tag notes: artist, title, album\n"),
            None
        );
        assert_eq!(audio_file_mime(b"ID3v2 frames are listed below.\n"), None);
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("hello, world".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(audio_file_mime(&utf16), None);
        // A header whose size is not syncsafe, or of an unknown version.
        assert_eq!(audio_file_mime(&padded(b"ID3\x04\0\0\x80\0\0\0")), None);
        assert_eq!(audio_file_mime(&padded(b"ID3\x05\0\0\0\0\0\0")), None);
        // Too short to tell, as in llama.cpp.
        assert_eq!(audio_file_mime(b"fLaC"), None);
        assert_eq!(audio_file_mime(b"RIFF\x24\0\0\0WAV"), None);
    }
}
