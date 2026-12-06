# 内置 HotPE 文档来源

`content/` 保存 HotPE 官方文档的 Markdown 源文件，固定到提交 `1f52dcbfdd6f7730287c7a2d1c6a76dfa966c17b`。`LICENSE-MIT` 保留上游许可与版权声明。Rust 应用编译时通过 `src/help.rs` 嵌入全部 34 篇，目录按网站公开的栏目排列，并收录仓库中的附加开发文档。 [上游源码](https://github.com/VirtualHotBar/HotPEDocsV2/tree/1f52dcbfdd6f7730287c7a2d1c6a76dfa966c17b/docs)

原始 Markdown 保留文章、代码、链接和上游媒体引用。VitePress 的动态组件、投稿或审核表单、远程截图和内嵌视频使用原站对应功能，原生应用的离线内容以文字文档为主。 [HotPE Docs](https://docs.hotpe.top/started.html)

`anchors.tsv` 记录 VitePress 2.0.0-alpha.16 从该固定版本生成的标题 ID，并带有对应的 Markdown 行号和原文。更新内置文章时应同步生成标题记录。Rust 测试逐行核对固定源文件的标题和 ID 唯一性。 [标题表](anchors.tsv) · [原生文档实现](../src/help.rs)

## 本地搜索索引

`search-index.json` 是固定版本构建产物 `docs/.vitepress/dist/assets/chunks/@localSearchIndexroot.DUo8aVgH.js` 导出的原始 JSON 字符串。构建使用 VitePress `2.0.0-alpha.16` 和上游锁文件中的 MiniSearch `7.2.0`，搜索配置为 `provider: "local"`。索引包含 750 个词项和 93 个可搜索章节，章节 URL 与 `anchors.tsv` 一一对应。索引保留词项、文章和字段的原始顺序，SHA-256 为 `bae3defcdc03dac380ed4ae453343d18a409da61be8a534a4831d824b4e0b7b1`。 [上游锁文件](https://github.com/VirtualHotBar/HotPEDocsV2/blob/1f52dcbfdd6f7730287c7a2d1c6a76dfa966c17b/pnpm-lock.yaml)

`search-oracle.json` 记录旧版搜索框前 16 个结果的有序 URL，覆盖全部 750 个索引词项和 74 个额外查询。824 组查询中有 21 组无匹配、33 组超过 16 条结果，74 组在前 16 条中出现同分。额外查询涵盖模糊匹配、前缀、大小写、中文和全角标点、多词、制表符、空白和特殊标题路径。以 `图标+文字` 为例，结果指向 `/devdoc/notice.html#图标-文字`，索引显示的上级标题依次为 `须知` 和 `Logo 素材`。构建产物和经锁文件完整性验证的 MiniSearch npm 包对这 824 组查询返回相同的完整结果及分值。

Node 只在提取索引和复现基准时使用。`LICENSE-MINISEARCH` 是锁定的 `minisearch-7.2.0.tgz` 内 `package/LICENSE.txt` 的原文，保留 Luca Ongaro 的版权和 MIT 许可。 [MiniSearch 7.2.0](https://www.npmjs.com/package/minisearch/v/7.2.0) · [许可](LICENSE-MINISEARCH)

从仓库根目录运行下列命令。第一个参数指向固定版本构建后的 `assets/chunks` 目录。脚本使用已提交的额外查询文本重新计算全部结果，并核验两个输入构建文件的 SHA-256。该过程无需安装 npm 依赖。

```sh
node --input-type=module - /path/to/docs/.vitepress/dist/assets/chunks rust/help <<'NODE'
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'
import vm from 'node:vm'

const [chunks, help] = process.argv.slice(2)
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex')
const readChunk = (name, hash) => {
  const bytes = readFileSync(`${chunks}/${name}`)
  assert.equal(sha256(bytes), hash)
  return bytes
}
const indexChunk = readChunk('@localSearchIndexroot.DUo8aVgH.js',
  '0d21fb3203d512e3195992ff939a194ad3802e65aa973662f5f14895109616dd')
const client = readChunk('VPLocalSearchBox.CTnrZU5J.js',
  'a4d9baed73f27ba7e24bb5a3d4308cc8cfae162e03bd487eb38256d00900faeb').toString('utf8')
const { default: index } = await import('data:text/javascript;base64,' + indexChunk.toString('base64'))
const indexSha256 = sha256(index)
assert.equal(indexSha256, 'bae3defcdc03dac380ed4ae453343d18a409da61be8a534a4831d824b4e0b7b1')
const terms = JSON.parse(index).index.map(([term]) => term)
const oraclePath = `${help}/search-oracle.json`
const previous = JSON.parse(readFileSync(oraclePath, 'utf8'))
const extra = previous.cases.slice(previous.indexTermCount).map(({ query }) => query)
const start = client.indexOf('const Nn="ENTRIES"')
const end = client.indexOf('class Vn{max;cache;')
assert.ok(start >= 0 && end > start)
const MiniSearch = vm.runInNewContext(client.slice(start, end) + '\nre', { console, setTimeout })
const search = MiniSearch.loadJSON(index, {
  fields: ['title', 'titles', 'text'],
  storeFields: ['title', 'titles'],
  searchOptions: { fuzzy: 0.2, prefix: true, boost: { title: 4, text: 2, titles: 1 } },
})
const cases = [...new Set([...terms, ...extra])].map(query => ({
  query,
  ids: search.search(query).slice(0, 16).map(({ id }) => id),
}))
writeFileSync(`${help}/search-index.json`, index)
writeFileSync(oraclePath, JSON.stringify({
  miniSearchVersion: '7.2.0', indexSha256, indexTermCount: terms.length, cases,
}, null, 2) + '\n')
NODE
```
