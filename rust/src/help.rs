mod search;

pub struct HelpTopic {
    pub id: &'static str,
    pub title: &'static str,
    pub section: &'static str,
    pub markdown: &'static str,
    pub in_sidebar: bool,
}

pub const HOME_TOPIC: &str = "index";
const HEADING_IDS: &str = include_str!("../help/anchors.tsv");

struct HelpHeading {
    topic: &'static str,
    line: usize,
    id: &'static str,
    source: &'static str,
}

macro_rules! topic {
    ($id:literal, $title:literal, $section:literal) => {
        topic!($id, $title, $section, true)
    };
    ($id:literal, $title:literal, $section:literal, $in_sidebar:literal) => {
        HelpTopic {
            id: $id,
            title: $title,
            section: $section,
            markdown: include_str!(concat!("../help/content/", $id, ".md")),
            in_sidebar: $in_sidebar,
        }
    };
}

const TOPICS: &[HelpTopic] = &[
    topic!("index", "HotPE 工具箱", "开始", false),
    topic!("started", "写在前面", "开始"),
    topic!("overview/state", "状态", "总览"),
    topic!("overview/thanks", "感谢", "总览"),
    topic!("overview/contract", "用户协议", "总览"),
    topic!("overview/donate", "关于捐赠", "总览"),
    topic!("matter/what_winpe", "HotPE是什么？", "常见问题"),
    topic!("matter/safety", "是否有后门,流氓行为？", "常见问题"),
    topic!(
        "matter/install_ud_error",
        "安装到U盘时出错怎么办？",
        "常见问题"
    ),
    topic!("matter/wifi", "HotPE支持WIFI吗？", "常见问题"),
    topic!("matter/aida64", "为什么AIDA64没有图标？", "常见问题"),
    topic!("course/down", "如何下载HotPE及模块", "教程"),
    topic!("course/install", "如何安装HotPE到U盘或系统", "教程"),
    topic!("course/intohotpe", "如何进入HotPE", "教程"),
    topic!("course/loadhpm", "如何加载模块", "教程"),
    topic!("course/edgeless", "使用Edgeless插件", "教程"),
    topic!("devdoc/hpm_guide", "介绍与指南", "模块生态"),
    topic!("devdoc/makehpm", "打包软件模块", "模块生态"),
    topic!("course/driver_hpm", "打包驱动模块", "模块生态"),
    topic!("devdoc/hpm_con", "模块投稿", "模块生态"),
    topic!("cooperation/permit", "开放授权", "开发者文档"),
    topic!("devdoc/shifthpm", "系统集成模块功能", "开发者文档"),
    topic!("cooperation/standard", "项目规范", "开发者文档"),
    topic!("cooperation/FirPE", "FirPE", "示例项目"),
    topic!("cooperation/GlassPE", "GlassPE", "示例项目"),
    topic!("cooperation/DawnPE", "DawnPE", "示例项目"),
    topic!("cooperation/CowPE", "CowPE", "示例项目"),
    topic!("cooperation/ComPE", "ComPE", "示例项目"),
    topic!("cooperation/PanDaPE", "PanDaPE", "示例项目"),
    topic!("cooperation/GlowPE", "GlowPE", "示例项目"),
    topic!("devdoc/API", "API", "开发者文档", false),
    topic!("devdoc/branch", "修改HotPE成为分支", "开发者文档", false),
    topic!("devdoc/dve_env", "开发环境", "开发者文档", false),
    topic!("devdoc/notice", "须知", "开发者文档", false),
];

pub fn topics() -> &'static [HelpTopic] {
    TOPICS
}

pub fn sidebar_topics() -> impl Iterator<Item = &'static HelpTopic> {
    TOPICS.iter().filter(|topic| topic.in_sidebar)
}

pub fn ranked_search(query: &str) -> Vec<(String, Vec<String>)> {
    search::ranked_search(query)
}

pub fn search_result_target(reference: &str) -> Option<(&str, String)> {
    let (path, fragment) = reference.strip_prefix('/')?.split_once('#')?;
    let topic = path.strip_suffix(".html")?;
    let fragment = decode_fragment(fragment)?;
    pinned_headings()
        .any(|heading| heading.topic == topic && heading.id == fragment)
        .then_some((topic, fragment))
}

pub fn page_neighbors(id: &str) -> [Option<&'static HelpTopic>; 2] {
    let mut previous = None;
    let mut sidebar = sidebar_topics();
    while let Some(topic) = sidebar.next() {
        if topic.id == id {
            return [previous, sidebar.next()];
        }
        previous = Some(topic);
    }
    // The pinned VitePress pager links off-sidebar articles to the first entry.
    if id != HOME_TOPIC && body(id).is_some() {
        return [None, sidebar_topics().next()];
    }
    [None, None]
}

pub fn body(id: &str) -> Option<&'static str> {
    TOPICS
        .iter()
        .find(|topic| topic.id == id)
        .map(|topic| topic.markdown)
}

pub fn display_markdown(id: &str) -> Option<String> {
    let markdown = body(id)?;
    if id == HOME_TOPIC {
        return Some(concat!(
            "**HotPE 工具箱**\n\n纯净、强大、优雅的WinPE\n\n",
            "[开始阅读](/started) · [查看仓库](https://github.com/VirtualHotBar/HotPEToolBox)\n\n",
            "**纯净**\n\n真正纯净、无广告、无劫持、无后门，装完系统后删除流氓软件的日子一去不复返！\n\n",
            "**强大**\n\n拥有丰富的驱动兼容性极强，内置50+实用工具有你需要的一切，丰富的模块使PE拥有无限可能。\n\n",
            "**优雅**\n\n一键安装无需多余操作，一切的界面以简洁、实用的设计语言使使用体验变得无比清爽。",
        ).to_owned());
    }

    Some(normalize_markdown(markdown))
}

fn pinned_headings() -> impl Iterator<Item = HelpHeading> {
    HEADING_IDS.lines().filter_map(|record| {
        let (topic, rest) = record.split_once('\t')?;
        let (line, rest) = rest.split_once('\t')?;
        let (id, source) = rest.split_once('\t')?;
        Some(HelpHeading {
            topic,
            line: line.parse().ok()?,
            id,
            source,
        })
    })
}

pub fn decode_fragment(fragment: &str) -> Option<String> {
    let mut remaining = fragment.as_bytes();
    let mut bytes = Vec::with_capacity(remaining.len());
    while let Some((&byte, rest)) = remaining.split_first() {
        if byte == b'%' {
            let (hex, rest) = rest.split_at_checked(2)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            bytes.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            remaining = rest;
        } else {
            bytes.push(byte);
            remaining = rest;
        }
    }
    String::from_utf8(bytes).ok()
}

pub fn anchor_prefix(topic: &str, id: &str) -> Option<String> {
    // One bundled link still uses the previous name of the API heading.
    let id = match (topic, id) {
        ("devdoc/API", "获取hotpe模块列表") => "获取模块列表",
        _ => id,
    };
    let heading = pinned_headings().find(|heading| heading.topic == topic && heading.id == id)?;
    let markdown = body(topic)?;
    let offset = match heading.line.checked_sub(1)? {
        0 => 0,
        lines => markdown.match_indices('\n').nth(lines - 1)?.0 + 1,
    };
    let (prefix, target) = markdown.split_at(offset);
    (target.lines().next() == Some(heading.source)).then(|| normalize_markdown(prefix))
}

pub fn normalize_markdown(markdown: &str) -> String {
    let mut rendered = String::new();
    let mut in_comment = false;
    let mut in_code = false;
    for line in markdown.lines() {
        let trimmed = line.trim();
        if in_comment || trimmed.starts_with("<!--") {
            in_comment = !trimmed.contains("-->");
            continue;
        }
        if trimmed.starts_with("```") {
            in_code = !in_code;
            rendered.push('\n');
            continue;
        }
        if in_code {
            if !trimmed.is_empty() {
                // Keep each line in a separate inline code span. Slint's text widget
                // interprets inline code and plain paragraphs in the same document.
                rendered.push_str("`` ");
                rendered.push_str(line.trim_end());
                rendered.push_str(" ``");
            }
            rendered.push('\n');
            continue;
        }

        let unquoted = line.trim_start_matches(['>', ' ']);
        let heading = unquoted.trim_start_matches('#');
        if heading != unquoted && heading.starts_with(' ') {
            rendered.push_str("\n**");
            rendered.push_str(heading.trim());
            rendered.push_str("**\n\n");
            continue;
        }
        if let Some(directive) = trimmed.strip_prefix(":::") {
            if let Some((_, title)) = directive.split_once(' ') {
                rendered.push_str("\n**");
                rendered.push_str(title);
                rendered.push_str("**\n\n");
            }
            continue;
        }
        if trimmed.len() >= 3 && trimmed.chars().all(|letter| letter == '-') {
            rendered.push('\n');
            continue;
        }
        let normalized = match trimmed {
            "<HpmUpload />" => "[在线投稿](https://api.hotpe.top/API/HotPE/ToLink/?id=hpm-con)",
            "<HpmAuditQuery />" => {
                "[在线查询审核结果](https://docs.hotpe.top/devdoc/hpm_con.html#审核结果)"
            }
            _ if trimmed.starts_with("<iframe ") => {
                "[观看介绍视频](https://www.bilibili.com/video/BV14q4y1V7dW/)"
            }
            _ => line.strip_prefix('>').map_or(line, str::trim_start),
        };
        let normalized = normalized
            .replace("![](/", "[查看图片](https://docs.hotpe.top/")
            .replace("![](", "[查看图片](")
            .replace(
                "<a href=\"https://www.hotpe.top/API/HotPE/ToLink?id=hpm-down-site\" target=\"_blank\" rel=\"noopener\">HPM模块</a>",
                "[HPM模块](https://www.hotpe.top/API/HotPE/ToLink?id=hpm-down-site)",
            );
        rendered.push_str(&normalized);
        rendered.push('\n');
    }
    rendered
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{
        HOME_TOPIC, anchor_prefix, body, decode_fragment, display_markdown, page_neighbors,
        pinned_headings, search_result_target, sidebar_topics, topics,
    };

    #[test]
    fn bundled_topics_have_unique_ids_and_readable_sources() {
        let mut ids = HashSet::new();
        assert_eq!(topics().len(), 34);
        for topic in topics() {
            assert!(ids.insert(topic.id), "duplicate help topic {}", topic.id);
            assert!(!topic.title.is_empty());
            assert!(!topic.section.is_empty());
            assert!(
                !topic.markdown.trim().is_empty(),
                "empty help topic {}",
                topic.id
            );
            assert_eq!(body(topic.id), Some(topic.markdown));
        }
        assert!(body("../LICENSE").is_none());
    }

    #[test]
    fn sidebar_membership_and_pager_match_the_pinned_docs() {
        let sidebar: Vec<_> = sidebar_topics().map(|topic| topic.id).collect();
        assert_eq!(sidebar.len(), 29);
        assert_eq!(sidebar[0], "started");
        assert_eq!(sidebar[28], "cooperation/GlowPE");
        assert!(!sidebar.contains(&HOME_TOPIC));
        for id in [
            "devdoc/API",
            "devdoc/branch",
            "devdoc/dve_env",
            "devdoc/notice",
        ] {
            assert!(!sidebar.contains(&id));
            assert!(body(id).is_some());
            assert_eq!(
                page_neighbors(id).map(|topic| topic.map(|topic| topic.id)),
                [None, Some("started")]
            );
        }
        assert_eq!(
            page_neighbors("cooperation/GlowPE").map(|topic| topic.map(|topic| topic.id)),
            [Some("cooperation/PanDaPE"), None]
        );
        assert!(page_neighbors(HOME_TOPIC).iter().all(Option::is_none));
    }

    #[test]
    fn native_docs_keep_navigation_and_offer_links_for_web_media() {
        let landing = display_markdown("index").unwrap();
        assert!(landing.contains("[开始阅读](/started)"));
        let install = display_markdown("course/install").unwrap();
        assert!(install.contains("**如何安装 HotPE 到 U 盘或系统**"));
        assert!(install.contains("[查看图片](https://"));
        assert!(!install.contains(":::"));
        assert!(
            display_markdown("started")
                .unwrap()
                .contains("[观看介绍视频]")
        );
        assert!(
            display_markdown("devdoc/hpm_con")
                .unwrap()
                .contains("[在线投稿]")
        );
        assert!(
            !display_markdown("overview/donate")
                .unwrap()
                .contains("<!--")
        );
    }

    #[test]
    fn heading_ids_match_the_pinned_articles_and_are_unique_within_each() {
        let mut locations = HashSet::new();
        let mut ids = HashSet::new();
        for heading in pinned_headings() {
            assert!(locations.insert((heading.topic, heading.line)));
            assert!(ids.insert((heading.topic, heading.id)));
            assert!(anchor_prefix(heading.topic, heading.id).is_some());
        }
        assert_eq!(locations.len(), 93);
    }

    #[test]
    fn search_results_only_accept_bundled_heading_paths() {
        for heading in pinned_headings() {
            let path = format!("/{}.html#{}", heading.topic, heading.id);
            assert_eq!(
                search_result_target(&path),
                Some((heading.topic, heading.id.into())),
                "{path}"
            );
        }
        assert_eq!(
            search_result_target("/overview/thanks.html#%E6%A8%A1%E5%9D%97"),
            Some(("overview/thanks", "模块".into()))
        );
        for outside in [
            "https://docs.hotpe.top/overview/thanks.html#模块",
            "/overview/thanks.html",
            "/overview/thanks.html#未知",
            "/overview/thanks.html#%GG",
            "/overview/thanks?source=local.html#模块",
            "//overview/thanks.html#模块",
        ] {
            assert!(search_result_target(outside).is_none(), "{outside}");
        }
    }

    #[test]
    fn anchor_prefix_uses_exact_decoded_ids_and_falls_back_for_missing_targets() {
        let modules = decode_fragment("%E6%A8%A1%E5%9D%97").unwrap();
        let thanks = anchor_prefix("overview/thanks", &modules).unwrap();
        assert!(thanks.contains("**捐赠HotPE的各位网友**"));
        assert!(!thanks.contains("**模块**"));
        let api = anchor_prefix("devdoc/API", "获取模块列表").unwrap();
        assert!(api.contains("**静默安装**"));
        assert!(!api.contains("**获取模块列表**"));
        assert_eq!(anchor_prefix("devdoc/API", "获取hotpe模块列表"), Some(api));
        assert_eq!(anchor_prefix("devdoc/API", "api"), Some(String::new()));
        assert!(anchor_prefix("devdoc/API", "missing").is_none());
        assert_eq!(decode_fragment("a+b%2Bc").as_deref(), Some("a+b+c"));
        for invalid in ["%", "%+1", "%G3", "%FF", "%E6%A8"] {
            assert!(decode_fragment(invalid).is_none(), "{invalid}");
        }
    }

    #[cfg(feature = "_ui")]
    #[test]
    fn every_document_can_be_rendered_as_native_styled_text() {
        for topic in topics() {
            let markdown = display_markdown(topic.id).unwrap();
            slint::StyledText::from_markdown(&markdown)
                .unwrap_or_else(|error| panic!("help topic {}: {error}", topic.id));
        }
    }
}
