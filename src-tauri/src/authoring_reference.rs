//! Structured lookup over SCRMaps chunks in the installed RAG index.
//! Only positions and parsed fields are cached. Documents stay in the index.

use crate::rag::{Hit, IndexEntry, MatchKind};
use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;

const BASE: &str = "https://www.scrmaps.com/tutorials/";

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Effect {
    id: u16,
    name: String,
    width: u16,
    height: u16,
    duration: f64,
    frames: u16,
    iscript: u16,
    keywords: Vec<String>,
}

impl Effect {
    // The corpus uses one human-readable metadata line so docs_get and the
    // wiki share the same values without a second payload or a layout change.
    fn parse(line: &str, keywords: Vec<String>) -> Option<Self> {
        let mut fields = line.split(" · ");
        let id = fields.next()?.strip_prefix("Image ID ")?.parse().ok()?;
        let name = fields.next()?.to_owned();
        let (w, h) = fields.next()?.strip_suffix(" px")?.split_once('×')?;
        let duration: f64 = fields.next()?.strip_suffix('초')?.parse().ok()?;
        let frames = fields.next()?.strip_suffix("프레임")?.parse().ok()?;
        let iscript = fields.next()?.strip_prefix("iscript ")?.parse().ok()?;
        let width = w.parse().ok()?;
        let height = h.parse().ok()?;
        if name.is_empty()
            || !duration.is_finite()
            || duration <= 0.0
            || width == 0
            || height == 0
            || frames == 0
            || fields.next().is_some()
        {
            return None;
        }
        Some(Self {
            id,
            name,
            width,
            height,
            duration,
            frames,
            iscript,
            keywords,
        })
    }
}

pub(crate) struct Reference {
    position: usize,
    terms: Vec<String>,
    effect: Option<Effect>,
}

impl Reference {
    pub(crate) fn from_chunk(position: usize, entry: &IndexEntry) -> Option<Self> {
        let (title, url) = entry
            .source
            .strip_prefix("[SCRMaps · ")?
            .strip_suffix(')')?
            .rsplit_once("](")?;
        let slug = url.strip_prefix(BASE)?;
        let keywords: Vec<String> = entry
            .text
            .lines()
            .find_map(|s| s.strip_prefix("검색어: "))?
            .split(" · ")
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let mut terms: Vec<_> = keywords.iter().map(|s| s.to_lowercase()).collect();
        let effect = if slug == "reference/images" {
            let line = entry.text.lines().find(|s| s.starts_with("Image ID "))?;
            let fx = Effect::parse(line, keywords)?;
            if title != format!("Image #{} {}", fx.id, fx.name) {
                return None;
            }
            let name = fx.name.to_lowercase();
            terms.extend(
                name.split(|c: char| !c.is_alphanumeric())
                    .filter(|s| s.len() >= 3)
                    .map(String::from),
            );
            terms.push(name);
            Some(fx)
        } else {
            terms.extend([slug.to_lowercase(), title.to_lowercase()]);
            None
        };
        terms.sort();
        terms.dedup();
        Some(Self {
            position,
            terms,
            effect,
        })
    }

    pub(crate) fn effect(&self) -> Option<&Effect> {
        self.effect.as_ref()
    }
}

static IMAGE_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:#|(?:image|이미지|이펙트|fx)\s*(?:id|번호)?\s*[:#]?\s*)([0-9]+)(?:번|$|[\s,])")
        .unwrap()
});
static SIZE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([0-9]+)\s*[x×*]\s*([0-9]+)").unwrap());
static TIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"([0-9]+(?:\.[0-9]+)?)\s*(?:초|seconds?\b|s\b)\s*(이하|이상|미만|초과|정도|전후|내외)?",
    )
    .unwrap()
});

struct EffectFilter {
    id: Option<u32>,
    size: Option<(u32, u32)>,
    seconds: Option<(f64, String)>,
    requested: bool,
}

impl EffectFilter {
    fn parse(query: &str) -> Self {
        let dimensions = SIZE.captures(query);
        let time = TIME.captures(query);
        let requested = query.starts_with('#')
            || ["이펙트", "effect", "이미지", "image", "fx"]
                .iter()
                .any(|term| query.contains(term));
        let id = IMAGE_ID.captures(query).and_then(|m| {
            let start = m.get(1)?.start();
            let is_measurement = [dimensions.as_ref(), time.as_ref()]
                .into_iter()
                .flatten()
                .any(|c| c.get(1).is_some_and(|n| n.start() == start));
            if !requested || is_measurement {
                return None;
            }
            m[1].parse().ok()
        });
        let size = dimensions.and_then(|m| {
            let w = m[1].parse().ok()?;
            let h = m[2].parse().ok()?;
            (w > 0 && h > 0).then_some((w, h))
        });
        let seconds = time.and_then(|m| {
            let span = m.get(0)?;
            let suffix = query[span.end()..].trim_start();
            if query[..span.start()].trim_end().ends_with("every")
                || ["마다", "간격", "주기", "후", "뒤", "당", "에 한", "쿨타임"]
                    .iter()
                    .any(|word| suffix.starts_with(word))
            {
                return None;
            }
            Some((
                m[1].parse().ok()?,
                m.get(2).map_or("", |s| s.as_str()).to_string(),
            ))
        });
        Self {
            id,
            size,
            seconds,
            requested,
        }
    }

    fn matches(&self, fx: &Effect) -> bool {
        if self.id.is_some_and(|id| id != u32::from(fx.id))
            || self
                .size
                .is_some_and(|size| size != (u32::from(fx.width), u32::from(fx.height)))
        {
            return false;
        }
        match &self.seconds {
            None => true,
            Some((time, op)) => match op.as_str() {
                "이하" => fx.duration <= *time,
                "이상" => fx.duration >= *time,
                "미만" => fx.duration < *time,
                "초과" => fx.duration > *time,
                "정도" | "전후" | "내외" => (fx.duration - time).abs() <= time * 0.2,
                _ => fx.duration == *time,
            },
        }
    }
}

/// An explicit effect constraint must also restrict semantic and reranker candidates.
pub(crate) fn search(
    index: &[IndexEntry],
    refs: &[Reference],
    query: &str,
    k: usize,
) -> (Vec<Hit>, bool) {
    let query = query.trim().to_lowercase();
    if query.is_empty() || k == 0 || refs.is_empty() {
        return (Vec::new(), false);
    }
    let filter = EffectFilter::parse(&query);
    let words: Vec<_> = query.split(|c: char| !c.is_alphanumeric()).collect();
    let matches = |s: &str| {
        if (s.is_ascii() && s.chars().all(char::is_alphanumeric)) || s.chars().count() == 1 {
            words.contains(&s)
        } else {
            query.contains(s)
        }
    };
    let named_effect = refs.iter().any(|reference| {
        reference.effect.is_some() && reference.terms.iter().any(|term| matches(term))
    });
    let constrained = filter.requested
        && (filter.id.is_some() || filter.size.is_some() || filter.seconds.is_some());
    let mut results = Vec::new();
    for reference in refs.iter() {
        let mut score = reference
            .terms
            .iter()
            .filter(|s| matches(s))
            .map(|s| s.chars().count().min(20))
            .sum::<usize>();
        if let Some(fx) = &reference.effect {
            if !filter.matches(fx) {
                continue;
            }
            if filter.id.is_some() {
                score += 100;
            } else if !named_effect
                && filter.requested
                && (filter.size.is_some()
                    || filter.seconds.is_some()
                    || matches!(query.as_str(), "이펙트" | "이펙트 목록" | "effects" | "fx"))
            {
                score = 1;
            } else if !filter.requested
                && filter.size.is_none()
                && filter.seconds.is_none()
                && !reference.terms.iter().any(|s| s.contains(&query))
            {
                continue;
            }
        } else if constrained || (score <= 2 && !reference.terms.contains(&query)) {
            continue;
        }
        if score > 0 {
            results.push((score, &index[reference.position]));
        }
    }
    results.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    let hits = results
        .into_iter()
        .take(k)
        .map(|(score, entry)| Hit {
            id: entry.id,
            tier_level: entry.tier_level,
            match_kind: MatchKind::Lexical,
            text: entry.text.clone(),
            source: entry.source.clone(),
            score: score as f32,
        })
        .collect();
    (hits, constrained)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::rag::Rag;
    use crate::rag_panel::{rag_article_payload, rag_search_payload};
    use std::collections::HashSet;

    pub(crate) fn corpus_rag() -> Rag {
        let path = std::path::PathBuf::from(std::env::var_os("RAG_RELEASE_INDEX").unwrap());
        let rag = Rag::from_index_file(&path, None).unwrap();
        let index = rag
            .references
            .iter()
            .map(|item| rag.entries()[item.position].clone())
            .collect();
        Rag::new(index, None)
    }

    #[test]
    #[ignore = "set RAG_RELEASE_INDEX to a local release artifact"]
    fn all_authoring_documents_are_unique_searchable_and_openable() {
        let rag = corpus_rag();
        assert_eq!(rag.len(), 156);
        assert_eq!(rag.effects().len(), 135);
        check_references(&rag);
    }

    fn check_references(rag: &Rag) {
        let mut ids = HashSet::new();
        let mut image_ids = HashSet::new();
        let mut topics = HashSet::new();
        for item in &rag.references {
            let entry = &rag.entries()[item.position];
            assert!(ids.insert(entry.id));
            assert_eq!(entry.tier_level, 2);
            let query = if let Some(fx) = &item.effect {
                assert!(image_ids.insert(fx.id));
                assert!(fx.id < 999 && fx.iscript < 412);
                assert!(fx.duration > 0.0 && fx.width > 0 && fx.height > 0 && fx.frames > 0);
                format!("Image ID {}", fx.id)
            } else {
                assert!(topics.insert(&entry.source));
                for label in ["구현 방법", "주의점", "검증 방법"] {
                    assert!(entry.text.contains(label));
                }
                entry
                    .text
                    .lines()
                    .next()
                    .unwrap()
                    .strip_prefix("제목: SCRMaps · ")
                    .unwrap()
                    .to_owned()
            };
            let found = rag_search_payload(rag, &query);
            let first = &found.hits[0];
            assert_eq!(first.id, format!("{:016x}", entry.id), "{query}");
            let article = rag_article_payload(rag, entry.id).unwrap();
            assert_eq!(article.text, first.text);
            assert!(article.url.unwrap().starts_with(BASE));
        }
        assert_eq!((image_ids.len(), topics.len(), ids.len()), (135, 21, 156));
    }

    #[test]
    #[ignore = "set RAG_RELEASE_INDEX to a built release artifact"]
    fn installed_release_returns_all_scrmaps_rows() {
        let path = std::path::PathBuf::from(std::env::var_os("RAG_RELEASE_INDEX").unwrap());
        let rag = Rag::from_index_file(&path, None).unwrap();
        check_references(&rag);
        let (hits, pool) = rag.search_hybrid_with_pool("이펙트 폭발 200×200 1초 이하", 10, 32);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits, pool);
        assert!(rag
            .search_hybrid("이펙트 폭발 200x200 0.84초 미만", 10)
            .is_empty());
    }

    #[test]
    #[ignore = "set RAG_RELEASE_INDEX to a local release artifact"]
    fn effect_queries_respect_names_dimensions_and_seconds() {
        let rag = corpus_rag();
        let search = |query: &str, k| super::search(rag.entries(), &rag.references, query, k).0;
        let hits = search("이펙트 폭발 200×200 1초 이하", 10);
        assert_eq!(hits.len(), 2);
        assert!(hits[0].text.contains("Image ID 214"));
        assert!(hits[1].text.contains("Image ID 333"));
        assert!(search("이펙트 폭발 200x200 0.84초 미만", 10).is_empty());
        assert!(search("이펙트 999x999", 10).is_empty());
        assert!(search("이펙트 야마토 1초 이상", 10)[0]
            .text
            .contains("Image ID 544"));
        assert!(search("이펙트 333", 1)[0].text.contains("Explosion2"));
        let storm = search("Psionic Storm", 10);
        assert_eq!(storm.len(), 4);
        assert!(storm.iter().all(|h| h.text.contains("Psionic Storm")));
        for q in [
            "",
            "  ",
            "chatEvent",
            "쿨타임 1초",
            "마린 생성",
            "미네랄 333",
            "Image ID 999",
        ] {
            assert!(search(q, 10).is_empty(), "{q}");
        }
    }

    #[test]
    #[ignore = "set RAG_RELEASE_INDEX to a local release artifact"]
    fn timing_and_unit_numbers_do_not_disable_general_search() {
        let rag = corpus_rag();
        for query in [
            "이펙트를 1초마다 생성하는 방법",
            "이펙트 1 초 간격으로 재생",
            "repeat effect every 2 seconds",
            "유닛 #33 생성",
            "이펙트 0x58D900 주소",
        ] {
            let (_, constrained) = super::search(rag.entries(), &rag.references, query, 10);
            assert!(!constrained, "{query}");
        }
        let hits = rag.search_hybrid("이펙트 200 x 200 1 초 이하 폭발", 10);
        assert_eq!(hits.len(), 2);
    }

    #[test]
    #[ignore = "set RAG_RELEASE_INDEX to a local release artifact"]
    fn lecture_topics_are_retrieved_in_the_jev_pool_too() {
        let rag = corpus_rag();
        for (query, slug) in [
            ("웨이브 밸런스", "wave-curve"),
            ("스킬 타임라인", "skill-timelines"),
            ("유닛 그룹 UnitGroup", "unit-collections"),
            ("렉 프로파일링 epTrace", "profiling"),
            ("영웅 부활", "cunit-handles"),
        ] {
            let (hits, pool) = rag.search_hybrid_with_pool(query, 5, 12);
            assert!(hits[0].source.ends_with(&format!("/{slug})")), "{query}");
            assert_eq!(hits, rag.search_hybrid(query, 5));
            assert!(pool.contains(&hits[0]));
        }
        let (hits, pool) = rag.search_hybrid_with_pool("이펙트 폭발 200x200 1초 이하", 10, 32);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits, pool);
        assert!(rag.search_hybrid("Image ID 999", 5).is_empty());
    }
}
