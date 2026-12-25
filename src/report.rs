//! fclones JSON 보고서를 스트리밍으로 읽는다. 묶음 하나를 읽을 때마다 콜백을 부르고 버린다.

use std::fmt;
use std::io::{self, Read};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use chrono::{DateTime, FixedOffset};
use serde::Deserialize;
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Stats {
    pub group_count: u64,
    pub total_file_count: u64,
    pub total_file_size: u64,
    pub redundant_file_count: u64,
    pub redundant_file_size: u64,
    pub missing_file_count: u64,
    pub missing_file_size: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Header {
    pub version: String,
    pub timestamp: DateTime<FixedOffset>,
    pub command: Vec<String>,
    pub base_dir: String,
    pub stats: Option<Stats>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Group {
    pub file_len: u64,
    pub file_hash: String,
    /// stfu8로 이스케이프된 경로
    pub files: Vec<String>,
}

pub enum Event {
    Header(Header),
    Group(Group),
}

/// 보고서를 읽으며 `sink`를 부른다. `sink`가 오류를 돌려주면 즉시 멈춘다.
pub fn read(reader: impl Read, mut sink: impl FnMut(Event) -> Result<()>) -> Result<()> {
    let mut failure = None;
    let mut json = serde_json::Deserializer::from_reader(reader);
    let result = json
        .deserialize_map(ReportVisitor {
            sink: &mut sink,
            failure: &mut failure,
        })
        .and_then(|()| json.end());
    if let Some(error) = failure {
        return Err(error);
    }
    result.context("fclones 보고서(JSON)를 읽을 수 없음")
}

struct ReportVisitor<'a, F> {
    sink: &'a mut F,
    failure: &'a mut Option<anyhow::Error>,
}

/// 콜백 오류를 보관하고 serde 쪽에는 중단 신호만 보낸다.
fn emit<E: serde::de::Error>(
    sink: &mut impl FnMut(Event) -> Result<()>,
    failure: &mut Option<anyhow::Error>,
    event: Event,
) -> Result<(), E> {
    sink(event).map_err(|error| {
        *failure = Some(error);
        E::custom("stopped")
    })
}

impl<'de, F: FnMut(Event) -> Result<()>> Visitor<'de> for ReportVisitor<'_, F> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("fclones 보고서 객체")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let (mut header, mut groups) = (false, false);
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "header" => {
                    header = true;
                    let value = map.next_value()?;
                    emit(self.sink, self.failure, Event::Header(value))?;
                }
                "groups" => {
                    groups = true;
                    map.next_value_seed(Groups {
                        sink: self.sink,
                        failure: self.failure,
                    })?;
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        if !header {
            return Err(serde::de::Error::missing_field("header"));
        }
        if !groups {
            return Err(serde::de::Error::missing_field("groups"));
        }
        Ok(())
    }
}

struct Groups<'a, F> {
    sink: &'a mut F,
    failure: &'a mut Option<anyhow::Error>,
}

impl<'de, F: FnMut(Event) -> Result<()>> DeserializeSeed<'de> for Groups<'_, F> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de, F: FnMut(Event) -> Result<()>> Visitor<'de> for Groups<'_, F> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("묶음 배열")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(group) = seq.next_element()? {
            emit(self.sink, self.failure, Event::Group(group))?;
        }
        Ok(())
    }
}

/// 읽은 바이트 수를 센다(진행률 표시용).
pub struct CountingReader<'a, R> {
    pub inner: R,
    pub count: &'a AtomicU64,
}

impl<R: Read> Read for CountingReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;

    const REAL: &str = include_str!("../fixtures/fclones-0.35.0.json");
    const EMPTY: &str = include_str!("../fixtures/fclones-0.35.0.empty.json");

    fn collect(json: &str) -> Result<(Header, Vec<Group>)> {
        let (mut header, mut groups) = (None, vec![]);
        read(json.as_bytes(), |event| {
            match event {
                Event::Header(h) => header = Some(h),
                Event::Group(g) => groups.push(g),
            }
            Ok(())
        })?;
        Ok((header.unwrap(), groups))
    }

    #[test]
    fn reads_real_output() {
        let (header, groups) = collect(REAL).unwrap();
        assert_eq!(header.version, "0.35.0");
        let stats = header.stats.unwrap();
        assert_eq!(stats.group_count as usize, groups.len());
        let files: usize = groups.iter().map(|g| g.files.len()).sum();
        assert_eq!(stats.total_file_count as usize, files);
        assert_eq!(groups[0].file_len, 50000);
        let decoded: Vec<_> = groups[1]
            .files
            .iter()
            .map(|p| crate::paths::decode(p).unwrap())
            .collect();
        assert!(decoded.contains(&"/data/demo/백업/back\\slash.txt".into()));
        assert!(decoded.contains(&"/data/demo/사진/line\nbreak.txt".into()));
    }

    #[test]
    fn reads_empty_report() {
        assert!(collect(EMPTY).unwrap().1.is_empty());
    }

    #[test]
    fn rejects_truncated_and_foreign_json() {
        assert!(collect(&REAL[..REAL.len() - 10]).is_err());
        assert!(collect("{\"hello\": 1}").is_err());
        assert!(collect("[]").is_err());
    }

    #[test]
    fn sink_error_stops_reading() {
        let mut seen = 0;
        let result = read(REAL.as_bytes(), |event| {
            if let Event::Group(_) = event {
                seen += 1;
                bail!("취소");
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err().to_string(), "취소");
        assert_eq!(seen, 1);
    }
}
