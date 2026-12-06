use std::{io::Read, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use flate2::read::MultiGzDecoder;
use reqwest::{Url, blocking::Client, header::CONTENT_ENCODING};
use serde::{Deserialize, Deserializer, de::DeserializeOwned};

mod download;
mod hpm_resume;
mod update;

pub use download::{DownloadProgress, DownloadRequest, download, download_client, download_hpm};
pub use hpm_resume::{
    LegacyHpmPartial, discard_hpm_partial, publish_legacy_hpm_partial, seed_legacy_hpm_partial,
};
pub use update::{PreparedUpdate, apply_update, cleanup_update_stages, prepare_update};

pub const DEFAULT_API: &str = "https://api.hotpe.top/";

#[derive(Clone)]
pub struct OnlineClient {
    base: Url,
    client: Client,
}

impl OnlineClient {
    pub fn new(base: &str) -> Result<Self> {
        let mut base = web_url(base)?;
        ensure!(
            base.query().is_none() && base.fragment().is_none(),
            "API 地址不能包含查询字符串或片段"
        );
        if !base.path().ends_with('/') {
            base.path_segments_mut()
                .map_err(|_| anyhow::anyhow!("API 地址无效"))?
                .push("");
        }

        let client = Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(15))
            .user_agent(concat!("HotPE_Client/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                let left_https = attempt.previous().iter().any(|url| url.scheme() == "https")
                    && attempt.url().scheme() != "https";
                if attempt.previous().len() >= 5 || left_https {
                    attempt.error("API 重定向不可用")
                } else {
                    attempt.follow()
                }
            }))
            .build()?;
        Ok(Self { base, client })
    }

    pub fn notice(&self) -> Result<Notice> {
        let response: NoticeResponse = self.get("API/HotPE/GetNotices/")?;
        Ok(response.into_notice())
    }

    pub fn updates(&self) -> Result<Updates> {
        let response: UpdateResponse = self.get("API/HotPE/GetUpdate/")?;
        Ok(response.data)
    }

    pub fn hpm_catalog(&self) -> Result<Vec<HpmCategory>> {
        let response: CatalogResponse = self.get("API/HotPE/GetHPMList/")?;
        ensure!(response.state == "success", "模块列表请求失败");
        Ok(response.data.into_iter().map(HpmCategory::from).collect())
    }

    fn get<T: DeserializeOwned>(&self, endpoint: &str) -> Result<T> {
        let url = self.base.join(endpoint)?;
        let response = self.client.get(url).send()?.error_for_status()?;
        if self.base.scheme() == "https" && response.url().scheme() != "https" {
            bail!("API 的响应未通过 HTTPS 返回");
        }
        // Reqwest removes Content-Encoding when it decompresses lowercase gzip.
        let encodings = response.headers().get_all(CONTENT_ENCODING);
        let mut encodings = encodings.iter();
        let encoded_gzip = encodings.next().is_some_and(|value| {
            let coding = value.as_bytes();
            coding.eq_ignore_ascii_case(b"gzip") || coding.eq_ignore_ascii_case(b"x-gzip")
        }) && encodings.next().is_none();
        let context = || format!("无法解析 API 返回数据：{endpoint}");
        let body = response.bytes().with_context(context)?;
        let mut decoded = Vec::new();
        let body = if encoded_gzip {
            MultiGzDecoder::new(body.as_ref())
                .read_to_end(&mut decoded)
                .with_context(context)?;
            decoded.as_slice()
        } else {
            body.as_ref()
        };
        // The legacy Fetch JSON decoder skips an initial UTF-8 byte order mark.
        let json = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body);
        serde_json::from_slice(json).with_context(context)
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct Notice {
    #[serde(default)]
    pub content: String,
    #[serde(rename = "type", default)]
    pub kind: String,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct Updates {
    pub pe: Option<Release>,
    pub client: Option<Release>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct Release {
    #[serde(default, deserialize_with = "string_or_number")]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(rename = "pushTime", default, deserialize_with = "string_or_number")]
    pub push_time: String,
    #[serde(default, deserialize_with = "nullable_string")]
    pub body: String,
    #[serde(default, deserialize_with = "optional_u64")]
    pub size: Option<u64>,
    #[serde(rename = "fileName", default)]
    pub file_name: String,
    #[serde(default, deserialize_with = "nullable_string")]
    pub download_url: String,
    #[serde(default, deserialize_with = "nullable_string")]
    pub download_url_github: String,
    #[serde(
        default,
        alias = "SHA256",
        deserialize_with = "optional_nonempty_string"
    )]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HpmCategory {
    pub name: String,
    pub modules: Vec<HpmModule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HpmModule {
    pub file_name: String,
    pub name: String,
    pub maker: String,
    pub version: String,
    pub description: String,
    pub modified: String,
    pub size: Option<u64>,
    pub download_url: String,
}

impl From<CatalogCategory> for HpmCategory {
    fn from(category: CatalogCategory) -> Self {
        Self {
            name: category.name,
            modules: category.list.into_iter().map(HpmModule::from).collect(),
        }
    }
}

impl From<CatalogModule> for HpmModule {
    fn from(module: CatalogModule) -> Self {
        let stem = module
            .name
            .rsplit_once('.')
            .filter(|(_, extension)| extension.eq_ignore_ascii_case("hpm"))
            .map_or(module.name.as_str(), |(stem, _)| stem);
        let mut fields = stem.splitn(4, '_');
        let name = fields.next().unwrap_or_default().to_owned();
        let maker = fields.next().unwrap_or_default().to_owned();
        let version = fields.next().unwrap_or_default().to_owned();
        let description = fields.next().unwrap_or_default().to_owned();
        Self {
            file_name: module.name,
            name,
            maker,
            version,
            description,
            modified: module.modified,
            size: module.size,
            download_url: module.link,
        }
    }
}

#[derive(Deserialize)]
struct NoticeResponse {
    data: NoticeEnvelope,
}

impl NoticeResponse {
    fn into_notice(self) -> Notice {
        match self.data {
            NoticeEnvelope::Direct(data) | NoticeEnvelope::Wrapped { data } => data.client,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NoticeEnvelope {
    Direct(NoticeData),
    Wrapped { data: NoticeData },
}

#[derive(Deserialize)]
struct NoticeData {
    client: Notice,
}

#[derive(Deserialize)]
struct UpdateResponse {
    data: Updates,
}

#[derive(Deserialize)]
struct CatalogResponse {
    state: String,
    #[serde(default)]
    data: Vec<CatalogCategory>,
}

#[derive(Deserialize)]
struct CatalogCategory {
    #[serde(rename = "class")]
    name: String,
    #[serde(default)]
    list: Vec<CatalogModule>,
}

#[derive(Deserialize)]
struct CatalogModule {
    name: String,
    #[serde(default, deserialize_with = "string_or_number")]
    modified: String,
    #[serde(default, deserialize_with = "optional_u64")]
    size: Option<u64>,
    #[serde(default, deserialize_with = "nullable_string")]
    link: String,
}

fn string_or_number<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<TextOrNumber>::deserialize(deserializer)?;
    Ok(match value {
        Some(TextOrNumber::Text(value)) => value,
        Some(TextOrNumber::Number(value)) => value.to_string(),
        None => String::new(),
    })
}

fn optional_u64<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<TextOrNumber>::deserialize(deserializer)?;
    Ok(match value {
        Some(TextOrNumber::Text(value)) => value.parse().ok(),
        Some(TextOrNumber::Number(value)) => value.as_u64(),
        None => None,
    })
}

fn nullable_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Option::unwrap_or_default)
}

fn optional_nonempty_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty()))
}

#[derive(Deserialize)]
#[serde(untagged)]
enum TextOrNumber {
    Text(String),
    Number(serde_json::Number),
}

fn web_url(value: &str) -> Result<Url> {
    let url = Url::parse(value).context("网址格式不正确")?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none(),
        "仅支持不含凭据的 HTTP 或 HTTPS 网址"
    );
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legacy_notice_and_both_release_assets() -> Result<()> {
        let notice: NoticeResponse =
            serde_json::from_str(r#"{"data":{"client":{"content":"中文公告","type":"info"}}}"#)?;
        let notice = notice.into_notice();
        assert_eq!(notice.content, "中文公告");
        assert_eq!(notice.kind, "info");

        let response: UpdateResponse = serde_json::from_str(
            r#"{"data":{
                "pe":{"id":"251209","fileName":"HotPE.iso","size":150},
                "client":{"id":251210,"fileName":"HotPE_Client.7z","size":"99","sha256":" ",
                          "download_url":"https://example.net/HotPE_Client.7z"}
            }}"#,
        )?;
        let pe = response.data.pe.context("expected PE release")?;
        let client = response.data.client.context("expected client release")?;
        assert_eq!(pe.file_name, "HotPE.iso");
        assert_eq!(client.file_name, "HotPE_Client.7z");
        assert_eq!(client.id, "251210");
        assert_eq!(client.size, Some(99));
        assert_eq!(client.sha256, None);
        Ok(())
    }

    #[test]
    fn parses_the_current_nested_notice_envelope() -> Result<()> {
        let response: NoticeResponse = serde_json::from_str(
            r#"{"state":"success","data":{"state":"success","data":{
                "client":{"content":"公告示例","type":"info"}
            }}}"#,
        )?;
        let notice = response.into_notice();
        assert_eq!(notice.content, "公告示例");
        assert_eq!(notice.kind, "info");
        Ok(())
    }

    #[test]
    fn unpublished_download_links_do_not_block_legacy_release_metadata() -> Result<()> {
        let response: UpdateResponse = serde_json::from_str(
            r#"{"data":{
                "pe":{"id":"251209","fileName":"HotPE.iso","size":150,
                      "download_url":"https://example.net/HotPE.iso",
                      "download_url_github":null},
                "client":{"id":"251210","fileName":"HotPE_Client.7z",
                          "download_url":null,
                          "download_url_github":"https://mirror.example/HotPE_Client.7z"}
            }}"#,
        )?;
        let pe = response.data.pe.context("PE release")?;
        assert_eq!(pe.download_url, "https://example.net/HotPE.iso");
        assert!(pe.download_url_github.is_empty());
        let client = response.data.client.context("client release")?;
        assert!(client.download_url.is_empty());
        assert_eq!(
            client.download_url_github,
            "https://mirror.example/HotPE_Client.7z"
        );
        Ok(())
    }

    #[test]
    fn null_release_notes_keep_the_pe_download_available() -> Result<()> {
        let response: UpdateResponse = serde_json::from_str(
            r#"{"data":{
                "pe":{"id":"260601","name":"HotPE","body":null,"fileName":"HotPE.260601.ISO",
                      "download_url":"https://example.net/HotPE.260601.ISO"},
                "client":{"id":"260602","fileName":"HotPE_Client.7z","body":"- 修复问题"}
            }}"#,
        )?;
        let pe = response.data.pe.context("PE release")?;
        assert_eq!(pe.id, "260601");
        assert_eq!(pe.file_name, "HotPE.260601.ISO");
        assert_eq!(pe.download_url, "https://example.net/HotPE.260601.ISO");
        assert!(pe.body.is_empty());
        let client = response.data.client.context("client release")?;
        assert_eq!(client.body, "- 修复问题");
        Ok(())
    }

    #[test]
    fn retains_catalog_order_and_legacy_hpm_metadata() -> Result<()> {
        let response: CatalogResponse = serde_json::from_str(
            r#"{"state":"success","data":[{"class":"推荐","list":[{
                 "name":"工具_作者_V2_说明_补充.HPM","size":"1024","modified":123,
                 "link":"https://example.net/tool.HPM"}]},{"class":"系统","list":[]}]}"#,
        )?;
        let categories: Vec<_> = response.data.into_iter().map(HpmCategory::from).collect();
        assert_eq!(categories[0].name, "推荐");
        assert_eq!(categories[1].name, "系统");
        let module = &categories[0].modules[0];
        assert_eq!(module.name, "工具");
        assert_eq!(module.maker, "作者");
        assert_eq!(module.version, "V2");
        assert_eq!(module.description, "说明_补充");
        assert_eq!(module.modified, "123");
        assert_eq!(module.size, Some(1024));
        Ok(())
    }

    #[test]
    fn unpublished_hpm_link_keeps_the_rest_of_its_catalog_downloadable() -> Result<()> {
        let response: CatalogResponse = serde_json::from_str(
            r#"{"state":"success","data":[{"class":"工具","list":[
                {"name":"待发布_作者_V1_说明.HPM","size":1024,"link":null},
                {"name":"可下载_作者_V1_说明.HPM","size":2048,
                 "link":"https://example.net/tool.HPM"}]}]}"#,
        )?;
        let category = response
            .data
            .into_iter()
            .map(HpmCategory::from)
            .next()
            .context("工具目录")?;
        assert_eq!(category.name, "工具");
        assert_eq!(category.modules.len(), 2);
        assert_eq!(category.modules[0].name, "待发布");
        assert!(category.modules[0].download_url.is_empty());
        assert_eq!(category.modules[1].name, "可下载");
        assert_eq!(
            category.modules[1].download_url,
            "https://example.net/tool.HPM"
        );
        Ok(())
    }

    #[test]
    fn requests_the_three_legacy_routes_and_decodes_their_data() -> Result<()> {
        use std::{
            io::{self, BufRead, BufReader, Write},
            net::TcpListener,
            thread,
        };

        // The notice is gzip-compressed UTF-8 JSON with an initial byte order mark.
        const GZIP_NOTICE: &[u8] =
            b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x02\x03\x7b\xbf\x7b\x7f\xb5\x52\x4a\x62\
            \x49\xa2\x92\x55\xb5\x52\x72\x4e\x66\x6a\x5e\x09\x98\x95\x9f\x57\x02\x66\
            \x2a\x3d\x6d\x5d\xf3\x74\x62\x97\x92\x8e\x52\x49\x65\x41\x2a\x90\x9f\x99\
            \x97\x96\xaf\x54\x5b\x5b\x0b\x00\x7a\x8a\xa2\xa8\x39\x00\x00\x00";
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let base = format!("http://{}/", listener.local_addr()?);
        let server = thread::spawn(move || -> io::Result<bool> {
            let mut gzip_requested = true;
            for (endpoint, body, coding) in [
                ("GetNotices", GZIP_NOTICE, "Content-Encoding: gzip\r\n"),
                (
                    "GetUpdate",
                    b"\xef\xbb\xbf{\"data\":{\"pe\":{\"id\":\"123\",\"fileName\":\"HotPE.iso\"}}}"
                        .as_slice(),
                    "",
                ),
                (
                    "GetHPMList",
                    r#"{"state":"success","data":[{"class":"工具","list":[]}]}"#.as_bytes(),
                    "",
                ),
                ("GetNotices", GZIP_NOTICE, "Content-Encoding: GZip\r\n"),
                ("GetNotices", GZIP_NOTICE, "Content-Encoding: x-gzip\r\n"),
                (
                    "GetNotices",
                    b"invalid gzip data".as_slice(),
                    "Content-Encoding: x-gzip\r\n",
                ),
            ] {
                let (mut socket, _) = listener.accept()?;
                socket.set_read_timeout(Some(Duration::from_secs(2)))?;
                let mut reader = BufReader::new(&socket);
                let mut line = String::new();
                reader.read_line(&mut line)?;
                assert_eq!(line, format!("GET /API/HotPE/{endpoint}/ HTTP/1.1\r\n"));
                let mut accepts_gzip = false;
                loop {
                    line.clear();
                    if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                        break;
                    }
                    accepts_gzip |= line.split_once(':').is_some_and(|(header, value)| {
                        header.eq_ignore_ascii_case("accept-encoding")
                            && value
                                .split(',')
                                .any(|coding| coding.trim().eq_ignore_ascii_case("gzip"))
                    });
                }
                gzip_requested &= accepts_gzip;
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{coding}Connection: close\r\n\r\n",
                    body.len()
                )?;
                socket.write_all(body)?;
            }
            Ok(gzip_requested)
        });
        let client = OnlineClient::new(&base)?;
        assert_eq!(client.notice()?.content, "公告");
        assert_eq!(client.updates()?.pe.context("PE release")?.id, "123");
        assert_eq!(client.hpm_catalog()?[0].name, "工具");
        assert_eq!(client.notice()?.content, "公告");
        assert_eq!(client.notice()?.content, "公告");
        let malformed = client.notice().expect_err("malformed gzip must fail");
        assert_eq!(
            malformed.to_string(),
            "无法解析 API 返回数据：API/HotPE/GetNotices/"
        );
        assert!(malformed.downcast_ref::<io::Error>().is_some());
        assert!(server.join().expect("API fixture server")?);
        Ok(())
    }

    #[test]
    fn joins_endpoints_under_configured_api_base() -> Result<()> {
        let client = OnlineClient::new("https://example.net/custom")?;
        assert_eq!(
            client.base.join("API/HotPE/GetUpdate/")?.as_str(),
            "https://example.net/custom/API/HotPE/GetUpdate/"
        );
        assert!(OnlineClient::new("ftp://example.net/").is_err());
        assert!(OnlineClient::new("https://name:secret@example.net/").is_err());
        assert!(OnlineClient::new("https://example.net/?query=1").is_err());
        Ok(())
    }
}
