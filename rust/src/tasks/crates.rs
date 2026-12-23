use std::cmp::Reverse;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use argh::FromArgs;
use rayon::prelude::*;

use crate::crates_dump::{self, VersionRow};

use semver::Version;
use serde::Deserialize;
use unicode_segmentation::UnicodeSegmentation;

use crate::frequency::FrequencyWord;
use crate::minify::Minifier;
use crate::tasks::Task;

const MAX_CRATE_SIZE: usize = 20 * 1000;
const CRATES_INDEX_PATH: &str = "../extension/index/crates.js";
// A prefix to filter out auto-generated google api crates.
// See https://github.com/huhu/rust-search-extension/issues/138
const GOOGLE_API_CRATES_FILTER_PREFIX: &str = "A complete library to interact with";

/// Crates task
#[derive(FromArgs)]
#[argh(subcommand, name = "crates")]
pub struct CratesTask {
    /// destination path
    #[argh(option, short = 'd', default = "CRATES_INDEX_PATH.to_string()")]
    dest_path: String,
    /// CSV path
    #[argh(option, short = 'p')]
    db_dump_path: String,
}

#[derive(Deserialize, Debug)]
struct Crate {
    name: String,
    description: String,
    #[serde(skip_deserializing, default = "default_version")]
    version: Version,
}

#[derive(Debug)]
struct WordCollector {
    words: Vec<String>,
}

impl WordCollector {
    fn new() -> Self {
        WordCollector { words: vec![] }
    }

    fn collect_crate_name(&mut self, name: &str) {
        self.words.extend(
            name.split(['_', '-'])
                .filter(|c| c.len() >= 3)
                .map(String::from)
                .collect::<Vec<_>>(),
        )
    }

    fn collect_crate_description(&mut self, description: &str) {
        self.words.extend(
            description
                .trim()
                .unicode_words() // Tokenize the description into words.
                .filter(|word| word.len() >= 3)
                .take(100)
                .map(String::from)
                .collect::<Vec<_>>(),
        );
    }

    // Get the most frequent words.
    fn get_frequency_words(self) -> Vec<FrequencyWord> {
        // A word to frequency mapping. Such as <"cargo", 100>.
        let mut frequency_mapping: HashMap<String, usize> = HashMap::new();
        self.words.into_iter().for_each(|word| {
            let count = frequency_mapping.entry(word).or_insert(0);
            *count += 1;
        });
        let mut frequency_words = frequency_mapping
            .into_par_iter()
            .map(|(word, frequency)| FrequencyWord { word, frequency })
            .collect::<Vec<FrequencyWord>>();
        frequency_words.par_sort_by_key(|b| Reverse(b.score()));
        frequency_words
    }
}

fn default_version() -> Version {
    Version::parse("0.0.0").unwrap()
}

fn generate_javascript_crates_index(crates: &[Crate], minifier: &Minifier) -> String {
    let mut contents = String::from("var N=null;");
    // <name, [optional description, version]>
    let crates_map: HashMap<String, (String, &Version)> = crates
        .into_par_iter()
        .map(|item| {
            (
                minifier.minify_crate_name(&item.name),
                (
                    minifier.minify_description(item.description.replace('\n', " ").trim()),
                    &item.version,
                ),
            )
        })
        .collect();
    let crate_index = format!(
        "const crateIndex={};",
        serde_json::to_string(&crates_map).unwrap()
    );
    contents.push_str(&Minifier::minify_js(&crate_index));
    contents
}

impl Task for CratesTask {
    fn execute(&self) -> crate::Result<()> {
        let mut crates: Vec<Crate> = Vec::new();
        let mut latest_versions: HashMap<u32, VersionRow> = HashMap::new();

        let mut crate_downloads = crates_dump::load_crate_downloads(&self.db_dump_path)?;
        crates_dump::for_each_version(&self.db_dump_path, |row| {
            match latest_versions.entry(row.crate_id) {
                Entry::Vacant(entry) => {
                    entry.insert(row);
                }
                Entry::Occupied(mut entry) => {
                    if crates_dump::created_at_is_newer(&row.created_at, &entry.get().created_at) {
                        entry.insert(row);
                    }
                }
            }
            Ok(())
        })?;

        // get top 20K of top downloaded crates
        crate_downloads.sort_by(|a, b| b.downloads.cmp(&a.downloads));
        let top_crates_id: HashSet<u32> = crate_downloads
            .iter()
            .map(|row| row.crate_id)
            .take(MAX_CRATE_SIZE + 1000)
            .collect();

        crates_dump::for_each_crate(&self.db_dump_path, |row| {
            if !top_crates_id.contains(&row.id) {
                return Ok(());
            }
            // Filter out auto-generated google api crates.
            if row.description.starts_with(GOOGLE_API_CRATES_FILTER_PREFIX) {
                return Ok(());
            }
            crates.push(Crate {
                name: row.name,
                description: row.description,
                version: latest_versions.get(&row.id).unwrap().num.clone(),
            });
            Ok(())
        })?;

        let mut collector = WordCollector::new();
        crates.iter().for_each(|item: &Crate| {
            collector.collect_crate_description(&item.description);
            collector.collect_crate_name(&item.name);
        });

        // Extract frequency word mapping
        let frequency_words = collector.get_frequency_words();
        let minifier = Minifier::new(&frequency_words);
        let mapping = minifier.get_key_to_word_mapping();
        let mut contents = format!(
            "let mapping=JSON.parse('{}');",
            serde_json::to_string(&mapping)?
        );
        contents.push_str(&generate_javascript_crates_index(&crates, &minifier));
        contents.push_str("export {mapping,crateIndex};");
        let path = Path::new(&self.dest_path);
        fs::write(path, &contents)?;
        println!("\nGenerate javascript crates index successful!");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crates_dump::write_test_dump;

    #[test]
    fn builds_index_from_dump_with_extra_versions_columns() {
        let dir = std::env::temp_dir().join("rse-crates-task-linecounts");
        let _ = std::fs::create_dir_all(&dir);
        let dump = dir.join("db-dump.tar.gz");
        let dest = dir.join("crates.js");
        write_test_dump(
            &dump,
            &[
                (
                    "crate_downloads.csv",
                    "crate_id,downloads,extra\n1,100,x\n2,90,x\n",
                ),
                (
                    "versions.csv",
                    "crate_id,created_at,num,linecounts,trustpub_data\n\
                     1,2024-01-01 00:00:00+00,1.0.0,\"{\"\"total_code_lines\"\": 3}\",\n\
                     1,2024-02-01 00:00:00+00,1.1.0,,\n\
                     2,2024-01-15 00:00:00+00,0.2.0,,\n",
                ),
                (
                    "crates.csv",
                    "id,name,description,trustpub_only,extra\n\
                     1,serde,\"A serialization framework\",f,x\n\
                     2,google-api,\"A complete library to interact with Google APIs\",f,x\n",
                ),
            ],
        );

        CratesTask {
            dest_path: dest.to_string_lossy().into_owned(),
            db_dump_path: dump.to_string_lossy().into_owned(),
        }
        .execute()
        .unwrap();

        let output = std::fs::read_to_string(&dest).unwrap();
        assert!(output.starts_with("let mapping=JSON.parse("), "{output}");
        assert!(
            output.contains("const crateIndex=") || output.contains("crateIndex="),
            "{output}"
        );
        assert!(output.contains("export {mapping,crateIndex};"), "{output}");
        assert!(output.contains("serde"), "{output}");
        assert!(output.contains("1.1.0"), "{output}");
        assert!(!output.contains("google-api"), "{output}");
        assert!(!output.contains("1.0.0"), "{output}");
    }
}
