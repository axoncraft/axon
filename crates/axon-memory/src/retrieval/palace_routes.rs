//! 记忆宫殿巡检路线（`palace/routes.md`）解析与查询匹配。
//!
//! 语法示例：
//! ```markdown
//! ## route:code-review
//! keywords: review, 代码审查, PR
//! - route:code-review#step1: 先查架构边界与错误处理
//! - route:code-review#step2: 检查并发锁与资源释放
//! ```

/// 一条匹配到当前查询的巡检路线。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchedPalaceRoute {
    /// 路线标识（如 `route:code-review`）。
    pub route_id: String,
    /// 该路线下所有步骤锚点前缀与提示。
    pub hints: Vec<String>,
}

struct ParsedRoute {
    route_id: String,
    keywords: Vec<String>,
    hints: Vec<String>,
}

fn parse_routes(routes_md: &str) -> Vec<ParsedRoute> {
    let mut routes: Vec<ParsedRoute> = Vec::new();
    let mut current: Option<ParsedRoute> = None;

    for raw in routes_md.lines() {
        let line = raw.trim();
        if let Some(heading) = line.strip_prefix("## ").or_else(|| line.strip_prefix("# ")) {
            if let Some(prev) = current.take() {
                routes.push(prev);
            }
            let id = heading
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim()
                .to_owned();
            if id.starts_with("route:") {
                current = Some(ParsedRoute {
                    route_id: id,
                    keywords: Vec::new(),
                    hints: Vec::new(),
                });
            }
            continue;
        }
        let Some(route) = current.as_mut() else {
            continue;
        };
        if let Some(kw_raw) = line
            .strip_prefix("keywords:")
            .or_else(|| line.strip_prefix("Keywords:"))
        {
            for kw in kw_raw.split([',', '，', ';', '；']) {
                let k = kw.trim().to_ascii_lowercase();
                if !k.is_empty() && !route.keywords.contains(&k) {
                    route.keywords.push(k);
                }
            }
        } else if let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            let trimmed = item.trim();
            if !trimmed.is_empty() {
                route.hints.push(trimmed.to_owned());
            }
        }
    }
    if let Some(last) = current {
        routes.push(last);
    }
    routes
}

/// 根据查询文本匹配 `palace/routes.md` 中的巡检路线。
#[must_use]
pub fn match_palace_routes(routes_md: &str, query: &str) -> Vec<MatchedPalaceRoute> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() || routes_md.trim().is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for route in parse_routes(routes_md) {
        let route_slug = route
            .route_id
            .strip_prefix("route:")
            .unwrap_or(&route.route_id)
            .to_ascii_lowercase();
        let matched =
            q.contains(&route_slug) || route.keywords.iter().any(|kw| q.contains(kw.as_str()));
        if matched {
            out.push(MatchedPalaceRoute {
                route_id: route.route_id,
                hints: route.hints,
            });
        }
    }
    out
}

/// 判断卡片的 `palace_loci` 是否命中任一已匹配路线。
#[must_use]
pub fn card_matches_palace_routes(palace_loci: &[String], matched: &[MatchedPalaceRoute]) -> bool {
    if palace_loci.is_empty() || matched.is_empty() {
        return false;
    }
    palace_loci.iter().any(|locus| {
        let l = locus.trim();
        matched
            .iter()
            .any(|m| l == m.route_id || l.starts_with(&format!("{}#", m.route_id)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_route_by_keyword_and_checks_card_loci() {
        let md = r#"
## route:code-review
keywords: 代码审查, review, PR
- route:code-review#step1: 检查错误边界
- route:code-review#step2: 检查并发安全
"#;
        let matched = match_palace_routes(md, "帮我做一下 PR 代码审查");
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].route_id, "route:code-review");
        assert!(card_matches_palace_routes(
            &["route:code-review#step2".to_owned()],
            &matched
        ));
        assert!(!card_matches_palace_routes(
            &["route:deploy#step1".to_owned()],
            &matched
        ));
    }
}
