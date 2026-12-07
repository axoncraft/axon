//! 输出过滤语言覆盖、Token 节省区间与耗时验收。

use std::time::{Duration, Instant};

use axon_output_filter::{
    OutputFilter, lsp_symbol_filter::LspFilterLevel, regex_fallback::Language,
};

const COMMON_LANGUAGE_COUNT: usize = 7;
const MIN_LSP_SUPPORT_PERCENT: usize = 80;
const LSP_FILTER_MAX: Duration = Duration::from_millis(100);
const REGEX_FILTER_MAX: Duration = Duration::from_millis(5);

#[test]
fn output_filter_acceptance_meets_language_savings_and_latency_contract() {
    let lsp_support_percent = lsp_support_percent();
    let regex_language_count = regex_language_count();
    let aggressive_read_savings = aggressive_read_savings();
    let lsp_filter_elapsed = timed(|| {
        let _ = OutputFilter
            .filter_code(
                rust_large_sample(),
                Language::Rust,
                LspFilterLevel::Aggressive,
            )
            .expect("aggressive 过滤应成功");
    });
    let regex_filter_elapsed = timed(|| {
        let _ = axon_output_filter::regex_fallback::RegexFallbackFilter
            .filter_minimal(rust_large_sample(), Language::Rust);
    });

    assert!(
        lsp_support_percent > MIN_LSP_SUPPORT_PERCENT,
        "lsp_support_percent={lsp_support_percent}"
    );
    assert_eq!(regex_language_count, COMMON_LANGUAGE_COUNT);
    assert!(
        (60..=90).contains(&aggressive_read_savings),
        "aggressive_read_savings={aggressive_read_savings}"
    );
    assert!(
        lsp_filter_elapsed < LSP_FILTER_MAX,
        "lsp_filter_elapsed={lsp_filter_elapsed:?}"
    );
    assert!(
        regex_filter_elapsed < REGEX_FILTER_MAX,
        "regex_filter_elapsed={regex_filter_elapsed:?}"
    );
}

fn lsp_support_percent() -> usize {
    let supported = language_cases()
        .into_iter()
        .filter(|case| {
            !OutputFilter
                .filter_code(case.source, case.language, LspFilterLevel::Aggressive)
                .expect("aggressive 过滤应成功")
                .filtered_content
                .is_empty()
        })
        .count();
    supported * 100 / COMMON_LANGUAGE_COUNT
}

fn regex_language_count() -> usize {
    language_cases()
        .into_iter()
        .filter(|case| Language::from_extension(case.extension) == case.language)
        .count()
}

fn aggressive_read_savings() -> u8 {
    OutputFilter
        .filter_code(
            rust_large_sample(),
            Language::Rust,
            LspFilterLevel::Aggressive,
        )
        .expect("aggressive 过滤应成功")
        .savings_pct
}

fn timed(operation: impl FnOnce()) -> Duration {
    let start = Instant::now();
    operation();
    start.elapsed()
}

struct LanguageCase {
    extension: &'static str,
    language: Language,
    source: &'static str,
}

fn language_cases() -> [LanguageCase; COMMON_LANGUAGE_COUNT] {
    [
        LanguageCase {
            extension: "js",
            language: Language::JavaScript,
            source: "import x from 'x';\nfunction run() { console.log(x); }\n",
        },
        LanguageCase {
            extension: "ts",
            language: Language::TypeScript,
            source: "export type User = { id: string };\nexport function run() { return 1; }\n",
        },
        LanguageCase {
            extension: "py",
            language: Language::Python,
            source: "import os\nclass Runner:\n    def run(self):\n        return os.getcwd()\n",
        },
        LanguageCase {
            extension: "rs",
            language: Language::Rust,
            source: "use std::path::Path;\npub struct Runner;\npub fn run() {}\n",
        },
        LanguageCase {
            extension: "java",
            language: Language::Java,
            source: "package demo;\npublic class Runner { public void run() {} }\n",
        },
        LanguageCase {
            extension: "cs",
            language: Language::CSharp,
            source: "public class Runner { public void Run() {} }\n",
        },
        LanguageCase {
            extension: "go",
            language: Language::Go,
            source: "package main\nfunc run() { println(\"ok\") }\n",
        },
    ]
}

fn rust_large_sample() -> &'static str {
    "use std::path::Path;\n\npub struct Runner {\n    name: String,\n}\n\npub fn run(path: &Path) -> usize {\n    let value = path.display().to_string();\n    let doubled = format!(\"{}{}\", value, value);\n    let normalized = doubled.replace('\\\\', \"/\");\n    normalized.len()\n}\n\npub fn collect() -> Vec<String> {\n    vec![\"alpha\".to_owned(), \"beta\".to_owned(), \"gamma\".to_owned()]\n}\n"
}
