use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

const MAX_INPUT_BYTES: u64 = 128 * 1024 * 1024;
const CUTOFF: usize = 5;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BenchmarkInput {
    schema_version: u32,
    #[serde(default)]
    retrieval_runs: Vec<RetrievalRun>,
    #[serde(default)]
    agent_runs: Vec<AgentRun>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RetrievalRun {
    profile: String,
    candidate_pool_id: String,
    cases: Vec<RetrievalCase>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RetrievalCase {
    question_id: String,
    candidate_page_ids: Vec<String>,
    ranked_page_ids: Vec<String>,
    relevant_page_ids: Vec<String>,
    candidate_evidence_ids: Vec<String>,
    ranked_evidence_ids: Vec<String>,
    relevant_evidence: Vec<RelevantEvidence>,
    extracted_evidence_ids: Vec<String>,
    rerank_latency_ms: f64,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct RelevantEvidence {
    evidence_id: String,
    grade: u8,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentRun {
    system: String,
    model: String,
    task_id: String,
    answer_correct: bool,
    claims_total: u32,
    claims_supported: u32,
    tool_calls: u32,
    total_latency_ms: f64,
    actual_input_tokens: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BenchmarkReport {
    schema_version: u32,
    retrieval: Vec<RetrievalSummary>,
    agent: Vec<AgentSummary>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RetrievalSummary {
    profile: String,
    question_count: usize,
    page_recall_at_5: f64,
    evidence_recall_at_5: f64,
    mean_reciprocal_rank: f64,
    ndcg: f64,
    extraction_coverage: f64,
    mean_rerank_latency_ms: f64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentSummary {
    system: String,
    model: String,
    task_count: usize,
    answer_accuracy: f64,
    citation_support_rate: Option<f64>,
    mean_tool_calls: f64,
    mean_total_latency_ms: f64,
    mean_actual_input_tokens: Option<f64>,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("research-bench: {error}");
        std::process::exit(2);
    }
}

fn run() -> Result<(), String> {
    let input_path = env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .ok_or("usage: research-bench <benchmark.json>")?;
    let metadata = fs::metadata(&input_path)
        .map_err(|e| format!("cannot inspect {}: {e}", input_path.display()))?;
    if metadata.len() > MAX_INPUT_BYTES {
        return Err(format!("input exceeds {MAX_INPUT_BYTES} bytes"));
    }
    let bytes =
        fs::read(&input_path).map_err(|e| format!("cannot read {}: {e}", input_path.display()))?;
    let input: BenchmarkInput =
        serde_json::from_slice(&bytes).map_err(|e| format!("invalid benchmark JSON: {e}"))?;
    if input.schema_version != 1 {
        return Err(format!(
            "unsupported schemaVersion {}",
            input.schema_version
        ));
    }
    if input.retrieval_runs.is_empty() && input.agent_runs.is_empty() {
        return Err("benchmark must contain retrievalRuns or agentRuns".into());
    }
    validate_retrieval(&input.retrieval_runs)?;
    validate_agent(&input.agent_runs)?;
    let report = BenchmarkReport {
        schema_version: 1,
        retrieval: input
            .retrieval_runs
            .iter()
            .map(summarize_retrieval)
            .collect(),
        agent: summarize_agent(&input.agent_runs),
    };
    let output =
        serde_json::to_string_pretty(&report).map_err(|e| format!("cannot encode report: {e}"))?;
    println!("{output}");
    Ok(())
}

fn validate_retrieval(runs: &[RetrievalRun]) -> Result<(), String> {
    let mut profiles = HashSet::new();
    let mut baseline_cases: Option<BTreeMap<&str, &RetrievalCase>> = None;
    let mut pool_id: Option<&str> = None;
    for run in runs {
        if !profiles.insert(run.profile.as_str()) {
            return Err(format!(
                "duplicate retrieval profile '{}'; combine its cases",
                run.profile
            ));
        }
        if run.profile.trim().is_empty() || run.candidate_pool_id.trim().is_empty() {
            return Err("retrieval profile and candidatePoolId must be non-empty".into());
        }
        if pool_id.is_some_and(|id| id != run.candidate_pool_id) {
            return Err("retrieval profiles must use the same candidatePoolId".into());
        }
        pool_id = Some(&run.candidate_pool_id);
        let mut cases = BTreeMap::new();
        for case in &run.cases {
            if case.question_id.trim().is_empty()
                || cases.insert(case.question_id.as_str(), case).is_some()
            {
                return Err(format!(
                    "profile '{}' has an empty or duplicate questionId",
                    run.profile
                ));
            }
            if !case.rerank_latency_ms.is_finite()
                || !(0.0..=1.0e12).contains(&case.rerank_latency_ms)
            {
                return Err(format!(
                    "profile '{}' has invalid rerankLatencyMs",
                    run.profile
                ));
            }
            let relevant_pages: HashSet<_> = case.relevant_page_ids.iter().collect();
            let relevant_ids: HashSet<_> = case
                .relevant_evidence
                .iter()
                .map(|r| &r.evidence_id)
                .collect();
            let candidate_pages: HashSet<_> = case.candidate_page_ids.iter().collect();
            let candidate_evidence: HashSet<_> = case.candidate_evidence_ids.iter().collect();
            if candidate_pages.len() != case.candidate_page_ids.len()
                || candidate_evidence.len() != case.candidate_evidence_ids.len()
                || relevant_pages.len() != case.relevant_page_ids.len()
                || relevant_ids.len() != case.relevant_evidence.len()
                || case.ranked_page_ids.iter().collect::<HashSet<_>>().len()
                    != case.ranked_page_ids.len()
                || case
                    .ranked_evidence_ids
                    .iter()
                    .collect::<HashSet<_>>()
                    .len()
                    != case.ranked_evidence_ids.len()
                || case
                    .relevant_evidence
                    .iter()
                    .any(|item| item.grade == 0 || item.grade > 3)
            {
                return Err(format!(
                    "profile '{}' contains duplicate IDs or invalid evidence grades",
                    run.profile
                ));
            }
            if case
                .ranked_page_ids
                .iter()
                .any(|id| !candidate_pages.contains(id))
                || case
                    .ranked_evidence_ids
                    .iter()
                    .any(|id| !candidate_evidence.contains(id))
            {
                return Err(format!(
                    "profile '{}' ranked an item outside its frozen candidate pool",
                    run.profile
                ));
            }
        }
        if let Some(expected) = &baseline_cases {
            if expected.len() != cases.len() {
                return Err("retrieval profiles must contain the same question IDs".into());
            }
            for (id, case) in expected {
                let Some(other) = cases.get(id) else {
                    return Err("retrieval profiles must contain the same question IDs".into());
                };
                if case.candidate_page_ids != other.candidate_page_ids
                    || case.candidate_evidence_ids != other.candidate_evidence_ids
                    || case.relevant_page_ids != other.relevant_page_ids
                    || case.relevant_evidence != other.relevant_evidence
                    || case.extracted_evidence_ids != other.extracted_evidence_ids
                {
                    return Err(format!(
                        "candidate pool, extraction, or qrels changed for questionId '{id}'"
                    ));
                }
            }
        } else {
            baseline_cases = Some(cases);
        }
    }
    Ok(())
}

fn validate_agent(runs: &[AgentRun]) -> Result<(), String> {
    if runs.is_empty() {
        return Ok(());
    }
    let mut keys = HashSet::new();
    let mut systems: HashMap<(&str, &str), HashSet<&str>> = HashMap::new();
    let mut system_names: HashMap<&str, HashSet<&str>> = HashMap::new();
    for run in runs {
        if run.system.trim().is_empty()
            || run.model.trim().is_empty()
            || run.task_id.trim().is_empty()
        {
            return Err("agent system, model, and taskId must be non-empty".into());
        }
        if run.claims_supported > run.claims_total
            || !run.total_latency_ms.is_finite()
            || !(0.0..=1.0e12).contains(&run.total_latency_ms)
        {
            return Err(format!("invalid agent metrics for task '{}'", run.task_id));
        }
        if !keys.insert((
            run.system.as_str(),
            run.model.as_str(),
            run.task_id.as_str(),
        )) {
            return Err(format!(
                "duplicate agent run for {} / {} / {}",
                run.system, run.model, run.task_id
            ));
        }
        systems
            .entry((&run.model, &run.system))
            .or_default()
            .insert(&run.task_id);
        system_names
            .entry(&run.model)
            .or_default()
            .insert(&run.system);
    }
    if let Some((model, _)) = system_names.iter().find(|(_, names)| names.len() < 2) {
        return Err(format!(
            "agent evaluation for model '{model}' must pair at least two systems"
        ));
    }
    let mut task_sets: HashMap<&str, HashSet<&str>> = HashMap::new();
    for ((model, _system), tasks) in systems {
        if task_sets
            .get(model)
            .is_some_and(|expected| expected != &tasks)
        {
            return Err(format!(
                "agent systems must run the same task set for model '{model}'"
            ));
        }
        task_sets.insert(model, tasks);
    }
    Ok(())
}

fn summarize_retrieval(run: &RetrievalRun) -> RetrievalSummary {
    let count = run.cases.len();
    let denominator = count.max(1) as f64;
    let mut page_recall = 0.0;
    let mut evidence_recall = 0.0;
    let mut reciprocal_rank = 0.0;
    let mut ndcg = 0.0;
    let mut extraction = 0.0;
    let mut latency = 0.0;
    for case in &run.cases {
        page_recall += recall_at(&case.ranked_page_ids, &case.relevant_page_ids, CUTOFF);
        let relevant: HashSet<_> = case
            .relevant_evidence
            .iter()
            .map(|r| r.evidence_id.as_str())
            .collect();
        evidence_recall += recall_at(
            &case.ranked_evidence_ids,
            &relevant
                .iter()
                .map(|s| (*s).to_string())
                .collect::<Vec<_>>(),
            CUTOFF,
        );
        reciprocal_rank += case
            .ranked_evidence_ids
            .iter()
            .position(|id| relevant.contains(id.as_str()))
            .map_or(0.0, |index| 1.0 / (index + 1) as f64);
        ndcg += ndcg_binary(&case.ranked_evidence_ids, &case.relevant_evidence);
        let extracted: HashSet<_> = case
            .extracted_evidence_ids
            .iter()
            .map(String::as_str)
            .collect();
        extraction += if relevant.is_empty() {
            0.0
        } else {
            relevant.intersection(&extracted).count() as f64 / relevant.len() as f64
        };
        latency += case.rerank_latency_ms;
    }
    RetrievalSummary {
        profile: run.profile.clone(),
        question_count: count,
        page_recall_at_5: page_recall / denominator,
        evidence_recall_at_5: evidence_recall / denominator,
        mean_reciprocal_rank: reciprocal_rank / denominator,
        ndcg: ndcg / denominator,
        extraction_coverage: extraction / denominator,
        mean_rerank_latency_ms: latency / denominator,
    }
}

fn recall_at<T: Eq + std::hash::Hash>(ranked: &[T], relevant: &[T], k: usize) -> f64 {
    if relevant.is_empty() {
        return 0.0;
    }
    let expected: HashSet<_> = relevant.iter().collect();
    let hits = ranked
        .iter()
        .take(k)
        .filter(|id| expected.contains(id))
        .count();
    hits as f64 / expected.len() as f64
}

fn ndcg_binary(ranked: &[String], relevant: &[RelevantEvidence]) -> f64 {
    if relevant.is_empty() {
        return 0.0;
    }
    let grades: HashMap<_, _> = relevant
        .iter()
        .map(|r| (r.evidence_id.as_str(), r.grade))
        .collect();
    let dcg = ranked
        .iter()
        .take(CUTOFF)
        .enumerate()
        .map(|(index, id)| {
            let grade = *grades.get(id.as_str()).unwrap_or(&0) as f64;
            (2f64.powf(grade) - 1.0) / ((index + 2) as f64).log2()
        })
        .sum::<f64>();
    let mut ideal: Vec<u8> = relevant.iter().map(|r| r.grade).collect();
    ideal.sort_unstable_by(|a, b| b.cmp(a));
    let idcg = ideal
        .iter()
        .take(CUTOFF)
        .enumerate()
        .map(|(index, grade)| (2f64.powf(*grade as f64) - 1.0) / ((index + 2) as f64).log2())
        .sum::<f64>();
    if idcg == 0.0 { 0.0 } else { dcg / idcg }
}

fn summarize_agent(runs: &[AgentRun]) -> Vec<AgentSummary> {
    let mut groups: BTreeMap<(&str, &str), Vec<&AgentRun>> = BTreeMap::new();
    for run in runs {
        groups
            .entry((&run.system, &run.model))
            .or_default()
            .push(run);
    }
    groups
        .into_iter()
        .map(|((system, model), rows)| {
            let count = rows.len().max(1) as f64;
            let correct = rows.iter().filter(|r| r.answer_correct).count() as f64;
            let claims_total: u64 = rows.iter().map(|r| r.claims_total as u64).sum();
            let claims_supported: u64 = rows.iter().map(|r| r.claims_supported as u64).sum();
            let tokens: Vec<_> = rows.iter().filter_map(|r| r.actual_input_tokens).collect();
            AgentSummary {
                system: system.into(),
                model: model.into(),
                task_count: rows.len(),
                answer_accuracy: correct / count,
                citation_support_rate: (claims_total > 0)
                    .then_some(claims_supported as f64 / claims_total as f64),
                mean_tool_calls: rows.iter().map(|r| r.tool_calls as f64).sum::<f64>() / count,
                mean_total_latency_ms: rows.iter().map(|r| r.total_latency_ms).sum::<f64>() / count,
                mean_actual_input_tokens: (!tokens.is_empty()).then(|| {
                    tokens
                        .iter()
                        .map(|token_count| *token_count as f64)
                        .sum::<f64>()
                        / tokens.len() as f64
                }),
            }
        })
        .collect()
}
