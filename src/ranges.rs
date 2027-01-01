//! 只送出檔案的一部分（HTTP Range），大的 PDF 不必整份下載就能看第一頁。對應 documents/ranges.py。

#[derive(Debug, PartialEq)]
pub enum Part {
    Whole,
    /// 第一個和最後一個位元組。
    Bytes(u64, u64),
    /// 不在檔案的範圍內。
    Outside,
}

/// 一次要好幾段，或看不懂的標頭，都送整份，HTTP 允許這樣做。
pub fn wanted(header: &str, size: u64) -> Part {
    let Some((first, last)) = header.trim().strip_prefix("bytes=").and_then(|range| range.split_once('-')) else { return Part::Whole };
    let is_number = |text: &str| text.len() <= 18 && text.bytes().all(|b| b.is_ascii_digit());
    if !is_number(first) || !is_number(last) || (first.is_empty() && last.is_empty()) {
        return Part::Whole;
    }
    let end = size.saturating_sub(1);
    match (first.parse::<u64>(), last.parse::<u64>()) {
        // 最後幾個位元組。
        (Err(_), Ok(count)) if count > 0 && size > 0 => Part::Bytes(size.saturating_sub(count), end),
        (Err(_), _) => Part::Outside,
        (Ok(first), Ok(last)) if last < first => Part::Whole,
        (Ok(first), _) if first >= size => Part::Outside,
        (Ok(first), last) => Part::Bytes(first, last.unwrap_or(end).min(end)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_range_headers_like_django() {
        for (header, expected) in [
            ("bytes=0-3", Part::Bytes(0, 3)),
            (" bytes=4- ", Part::Bytes(4, 9)),
            ("bytes=2-99", Part::Bytes(2, 9)),
            ("bytes=-3", Part::Bytes(7, 9)),
            ("bytes=-99", Part::Bytes(0, 9)),
            ("bytes=-0", Part::Outside),
            ("bytes=10-", Part::Outside),
            ("bytes=5-4", Part::Whole),
            ("bytes=0-1,3-4", Part::Whole),
            ("bytes=-", Part::Whole),
            ("bytes=+1-2", Part::Whole),
            ("items=0-3", Part::Whole),
            ("bytes=0-1234567890123456789", Part::Whole),
            ("", Part::Whole),
        ] {
            assert_eq!(wanted(header, 10), expected, "{header}");
        }
        assert_eq!(wanted("bytes=0-", 0), Part::Outside);
    }
}
