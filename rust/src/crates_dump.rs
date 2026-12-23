//! Read the crates.io database dump CSVs needed to build the crates index.
//!
//! Columns are looked up by header name, so newly added dump fields such as
//! `versions.linecounts` are ignored instead of failing deserialization.

use std::collections::HashMap;
use std::fs::File;
use std::path::Path;

use csv::StringRecord;
use flate2::read::GzDecoder;
use semver::Version;
use tar::Archive;

#[derive(Debug, Clone)]
pub struct CrateDownloadRow {
    pub crate_id: u32,
    pub downloads: u64,
}

#[derive(Debug, Clone)]
pub struct VersionRow {
    pub crate_id: u32,
    pub created_at: String,
    pub num: Version,
}

#[derive(Debug, Clone)]
pub struct CrateRow {
    pub id: u32,
    pub name: String,
    pub description: String,
}

pub fn load_crate_downloads(path: impl AsRef<Path>) -> crate::Result<Vec<CrateDownloadRow>> {
    let mut rows = Vec::new();
    visit_csv(path.as_ref(), "crate_downloads.csv", |headers, record| {
        rows.push(CrateDownloadRow {
            crate_id: parse_u32(headers.get(record, "crate_id")?, "crate_id")?,
            downloads: parse_u64(headers.get(record, "downloads")?, "downloads")?,
        });
        Ok(())
    })?;
    Ok(rows)
}

pub fn for_each_version(
    path: impl AsRef<Path>,
    mut f: impl FnMut(VersionRow) -> crate::Result<()>,
) -> crate::Result<()> {
    visit_csv(path.as_ref(), "versions.csv", |headers, record| {
        f(VersionRow {
            crate_id: parse_u32(headers.get(record, "crate_id")?, "crate_id")?,
            created_at: headers.get(record, "created_at")?.to_string(),
            num: parse_version(headers.get(record, "num")?)?,
        })
    })
}

pub fn for_each_crate(
    path: impl AsRef<Path>,
    mut f: impl FnMut(CrateRow) -> crate::Result<()>,
) -> crate::Result<()> {
    visit_csv(path.as_ref(), "crates.csv", |headers, record| {
        f(CrateRow {
            id: parse_u32(headers.get(record, "id")?, "id")?,
            name: headers.get(record, "name")?.to_string(),
            description: headers.get(record, "description")?.to_string(),
        })
    })
}

pub fn created_at_is_newer(candidate: &str, current: &str) -> bool {
    normalize_timestamp(candidate) > normalize_timestamp(current)
}

struct Headers {
    index: HashMap<String, usize>,
}

impl Headers {
    fn from_record(record: &StringRecord) -> Self {
        let mut index = HashMap::new();
        for (i, name) in record.iter().enumerate() {
            index.insert(name.to_string(), i);
        }
        Self { index }
    }

    fn get<'a>(&self, record: &'a StringRecord, name: &str) -> crate::Result<&'a str> {
        let idx = *self
            .index
            .get(name)
            .ok_or_else(|| format!("missing column `{name}`"))?;
        record
            .get(idx)
            .ok_or_else(|| format!("missing value for column `{name}`").into())
    }
}

fn visit_csv<F>(dump_path: &Path, file_name: &str, mut f: F) -> crate::Result<()>
where
    F: FnMut(&Headers, &StringRecord) -> crate::Result<()>,
{
    let file = File::open(dump_path)?;
    let mut archive = Archive::new(GzDecoder::new(file));
    for entry in archive.entries()? {
        let entry = entry?;
        let path = entry.path()?;
        if path.file_name().and_then(|name| name.to_str()) != Some(file_name) {
            continue;
        }
        return read_csv(entry, file_name, &mut f);
    }
    Err(format!("{} not found in {}", file_name, dump_path.display()).into())
}

fn read_csv<R, F>(reader: R, file_name: &str, f: &mut F) -> crate::Result<()>
where
    R: std::io::Read,
    F: FnMut(&Headers, &StringRecord) -> crate::Result<()>,
{
    let mut csv = csv::Reader::from_reader(reader);
    let headers = Headers::from_record(csv.headers()?);
    let mut record = StringRecord::new();
    let mut line = 1usize;
    while csv.read_record(&mut record)? {
        line += 1;
        f(&headers, &record).map_err(|err| format!("{file_name} line {line}: {err}"))?;
    }
    Ok(())
}

fn parse_u32(value: &str, column: &str) -> crate::Result<u32> {
    value
        .parse()
        .map_err(|err| format!("invalid {column} `{value}`: {err}").into())
}

fn parse_u64(value: &str, column: &str) -> crate::Result<u64> {
    value
        .parse()
        .map_err(|err| format!("invalid {column} `{value}`: {err}").into())
}

fn parse_version(value: &str) -> crate::Result<Version> {
    if let Ok(version) = value.parse() {
        return Ok(version);
    }
    // Historical crates.io versions that are not valid semver as published.
    let compat = match value {
        "0.0.1-001" => "0.0.1-1",
        "0.3.0-alpha.01" => "0.3.0-alpha.1",
        "0.4.0-alpha.00" => "0.4.0-alpha.0",
        "0.4.0-alpha.01" => "0.4.0-alpha.1",
        _ => {
            return Err(format!("invalid version `{value}`").into());
        }
    };
    Ok(compat.parse()?)
}

fn normalize_timestamp(value: &str) -> String {
    let value = value.strip_suffix("+00").unwrap_or(value).trim();
    match value.split_once('.') {
        Some((base, frac)) => {
            let mut frac: String = frac.chars().take(6).collect();
            while frac.len() < 6 {
                frac.push('0');
            }
            format!("{base}.{frac}")
        }
        None => format!("{value}.000000"),
    }
}

#[cfg(test)]
pub(crate) fn write_test_dump(path: &Path, files: &[(&str, &str)]) {
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;
    use tar::{Builder, Header};

    let file = File::create(path).unwrap();
    let encoder = GzEncoder::new(file, Compression::default());
    let mut builder = Builder::new(encoder);
    for (name, contents) in files {
        let mut header = Header::new_gnu();
        header
            .set_path(format!("2026-12-23-020025/data/{name}"))
            .unwrap();
        header.set_size(contents.len() as u64);
        header.set_cksum();
        builder.append(&header, contents.as_bytes()).unwrap();
    }
    let encoder = builder.into_inner().unwrap();
    encoder.finish().unwrap().flush().unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_unknown_versions_columns_including_linecounts() {
        let dir = std::env::temp_dir().join("rse-crates-dump-linecounts");
        let _ = std::fs::create_dir_all(&dir);
        let dump = dir.join("db-dump.tar.gz");
        write_test_dump(
            &dump,
            &[
                (
                    "crate_downloads.csv",
                    "crate_id,downloads,future_downloads_col\n1,42,ignored\n",
                ),
                (
                    "versions.csv",
                    "crate_id,created_at,num,linecounts,trustpub_data,future_col\n\
                     1,2024-01-01 00:00:00.1+00,1.0.0,\"{\"\"total_code_lines\"\": 10}\",,extra\n\
                     1,2024-06-01 00:00:00.20+00,1.2.0,,,extra\n",
                ),
                (
                    "crates.csv",
                    "id,name,description,trustpub_only,future_crate_col\n\
                     1,serde,A serialization framework,f,ignored\n",
                ),
            ],
        );

        let downloads = load_crate_downloads(&dump).unwrap();
        assert_eq!(downloads.len(), 1);
        assert_eq!(downloads[0].crate_id, 1);
        assert_eq!(downloads[0].downloads, 42);

        let mut versions = Vec::new();
        for_each_version(&dump, |row| {
            versions.push(row);
            Ok(())
        })
        .unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[1].num, Version::parse("1.2.0").unwrap());
        assert!(created_at_is_newer(
            &versions[1].created_at,
            &versions[0].created_at
        ));

        let mut crates = Vec::new();
        for_each_crate(&dump, |row| {
            crates.push(row);
            Ok(())
        })
        .unwrap();
        assert_eq!(crates[0].name, "serde");
        assert_eq!(crates[0].description, "A serialization framework");
    }

    #[test]
    fn missing_required_column_is_an_error() {
        let dir = std::env::temp_dir().join("rse-crates-dump-missing-col");
        let _ = std::fs::create_dir_all(&dir);
        let dump = dir.join("db-dump.tar.gz");
        write_test_dump(
            &dump,
            &[(
                "versions.csv",
                "crate_id,created_at\n1,2024-01-01 00:00:00\n",
            )],
        );

        let err = for_each_version(&dump, |_| Ok(())).unwrap_err().to_string();
        assert!(err.contains("missing column `num`"), "{err}");
    }
}
