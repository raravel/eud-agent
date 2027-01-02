use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine;
use parking_lot::Mutex;
use serde_json::{json, Value};

use super::{client::Screenshot, group::GameGroup};

#[derive(Clone, Debug)]
pub struct Gallery {
    folder: PathBuf,
    recent: Arc<Mutex<VecDeque<Value>>>,
}

impl Gallery {
    pub fn new(base: &std::path::Path, session: &str) -> Self {
        Self {
            folder: base
                .join("map-test-shots")
                .join(crate::bootstrap::sha256_hex_bytes(session.as_bytes())),
            recent: Arc::default(),
        }
    }

    pub fn attach(&self, group: &GameGroup) {
        for (index, client) in group.clients().iter().enumerate() {
            client.set_gallery(self.clone(), index + 1);
        }
    }

    pub fn push(&self, player: usize, shot: &Screenshot) {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let path = self.folder.join(format!("{id}.png"));
        let mut item = json!({
            "id":id, "player":player, "tick":shot.tick, "name":shot.name.chars().take(80).collect::<String>()
        });
        if !shot.png.starts_with(b"\x89PNG\r\n\x1a\n") || shot.png.len() > 4 * 1024 * 1024 {
            item["error"] = json!(true);
        } else {
            item["png"] = json!(base64::engine::general_purpose::STANDARD.encode(&shot.png));
            if std::fs::create_dir_all(&self.folder)
                .and_then(|_| std::fs::write(path, &shot.png))
                .is_err()
            {
                item["unsaved"] = json!(true);
            }
        }
        let mut recent = self.recent.lock();
        recent.push_back(item);
        while recent.len() > 24 {
            recent.pop_front();
        }
    }

    pub fn since(&self, after: Option<&str>) -> Vec<Value> {
        let recent = self.recent.lock();
        let start = after
            .and_then(|id| recent.iter().position(|s| s["id"] == id))
            .map_or(0, |i| i + 1);
        recent.iter().skip(start).take(4).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshots_are_ordered_isolated_and_never_overwrite_each_other() {
        let root = tempfile::tempdir().unwrap();
        let gallery = Gallery::new(root.path(), "a");
        let shot = Screenshot {
            name: "../same".into(),
            tick: 8,
            width: 640,
            height: 480,
            png: b"\x89PNG\r\n\x1a\n".to_vec(),
        };
        gallery.push(1, &shot);
        let first = gallery.since(None);
        gallery.push(2, &shot);
        let next = gallery.since(first[0]["id"].as_str());
        assert_eq!(next.len(), 1);
        assert_eq!(next[0]["player"], 2);
        assert_ne!(first[0]["id"], next[0]["id"]);
        assert_eq!(std::fs::read_dir(&gallery.folder).unwrap().count(), 2);
        assert!(Gallery::new(root.path(), "b").since(None).is_empty());
    }
}
