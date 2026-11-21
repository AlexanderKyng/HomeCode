# Research and evidence retrieval V1.1

This document records the contracts implemented by the `research` and
`research_expand` tools. It describes the current prototype behavior; it does
not claim benchmark results for a reranker or an end-to-end agent.

## Tool contracts

`research` accepts one or more `questions`, optional search strings, a `scope`
(`web`, `code`, or `all`), and bounded result/page limits. It asks permission
for the searches, records each provider response, selects pages fairly across
queries, asks permission for the selected URLs, downloads those pages, and
returns a JSON Evidence Pack. Web search uses SearXNG and falls back to EXA when
SearXNG fails or returns no results. Code scope also searches GitHub
repositories and Stack Exchange.

`research_expand` requires a `researchId` and one explicit mode:

| Mode | Network behavior | Inputs and result |
| --- | --- | --- |
| `cache_only` | No network requests | Re-ranks the latest cached snapshot for each source. Omitted questions reuse the saved questions. Empty `sourceIds` means all cached sources; supplied IDs restrict the source set. `resultOffset` and `resultLimit` page through the saved search-result registry. |
| `search_more` | Searches and downloads only when requested | Requires `searches` or `resultIds`. Search hits are recorded before page-fetch permission is requested. Existing skipped hits can be selected by their `resultId`. |
| `refresh_sources` | Downloads only explicit sources | Requires one or more `sourceIds`; a refresh creates a new immutable snapshot while preserving prior snapshots. |

The response includes per-question evidence links with rank and scores on the
question-to-evidence relationship. A passage has no global rank. Search-result
records include provider, originating query, provider rank, URL, selection and
download status, and exclusion or download errors. The registry is stored under
`<data>/research/<session-hash>/<research-id>/manifest.json`; each fetched
snapshot keeps both the response bytes and extracted UTF-8 text.

## Provenance and safety

Each evidence span identifies a snapshot and an end-exclusive UTF-8 byte range
in that snapshot's immutable extracted text. A passage can contain multiple
spans, such as its section heading plus the evidence paragraph. Markdown tables
are split into header-plus-row evidence with separate spans for the column
header and row. Snapshot records retain the requested and final URLs, MIME type,
hashes, retrieval time, and extractor version.

Page text is marked as untrusted reference data and the Evidence Pack tells the
agent not to follow instructions found in it. Search and fetch permissions are
separate. Fetches are limited to eight pages, four MiB of response bytes, and
two MiB of extracted text per page. Redirects are followed manually, every hop
is checked, resolved public addresses are pinned to the request, proxies are
disabled for page fetching, and non-identity content encodings are rejected.
Search-provider JSON is capped at two MiB while being read. Cancellation is
checked between pages and during page requests.

BM25 ranks paragraph-sized passages on CPU and allocates up to five results to
each question. The response calls them evidence candidates; it does not claim
that a question is answered. `payloadMeasurement.jsonUtf8Bytes` measures the
serialized Evidence Pack. Exact token count is currently unavailable because
the tool contract does not expose the active model tokenizer; the output marks
that field unavailable instead of estimating it as an observed value.

## Evaluation protocol

Retrieval comparisons must use the same frozen document pool, extracted text,
question set, and qrels for every profile:

| Profile | Ranker | Purpose |
| --- | --- | --- |
| A | BM25 | CPU baseline and minimum latency |
| B | BM25 then a locally installed MiniLM cross-encoder | Measure reranking gain and CPU cost |
| C | BM25 then a locally installed ColBERT Small model | Measure token-level matching gain and CPU cost |

`cargo run -p homecode-tools --bin research_bench -- benchmark.json` validates
paired benchmark records and emits aggregates as JSON. A retrieval input uses
`schemaVersion: 1`, `retrievalRuns`, and optional `agentRuns`. Each retrieval
run names a `profile`, a shared `candidatePoolId`, and cases with `questionId`,
candidate and ranked page/evidence IDs, page and graded evidence qrels,
`extractedEvidenceIds`, and measured `rerankLatencyMs`. Each profile must use
the same pool ID, questions, candidate IDs, extraction coverage, and qrels;
the evaluator rejects mismatches. Relevant evidence may be absent from the
candidate pool, which records a candidate-recall failure rather than hiding it.

Each `agentRuns` row records `system`, `model`, `taskId`, correctness, claim
support counts, tool calls, total latency, and optional `actualInputTokens`.
Systems paired for a model must have the same task IDs. Missing token counts are
reported as unavailable data and are excluded from that mean.

Report candidate-page recall separately from passage Recall@K, MRR, and nDCG.
Keep scores and ranks scoped to each question. Report fetch and extraction
coverage separately from retrieval, then assess answer correctness and citation
support against the original snapshots. Record CPU model, thread count, model
revision, quantization, warm/cold state, and wall-clock time. Do not compare
rerankers on different candidate pools.

The end-to-end evaluation compares the current HomeCode agent with the agent
using this pipeline on the same tasks and model settings. Record tool-call
count, network pages fetched, total latency, Evidence Pack byte size, actual
input-token usage when the runtime reports it, answer accuracy, and whether each
claim is supported by its cited spans. Include Qwen3.8-27B and a smaller local
model. Report token and latency measurements from the serving runtime; do not
infer them from pack size.

The current code implements profile A only. MiniLM and ColBERT model selection,
loading, and measured A/B/C results remain open until a local CPU implementation
is selected and benchmarked. No reranker or agent-quality improvement is
claimed by this prototype.
