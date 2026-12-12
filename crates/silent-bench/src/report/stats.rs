use crate::report::model::RunSample;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub rps_median: Option<f64>,
    pub rps_min: Option<f64>,
    pub rps_max: Option<f64>,
    pub p50_us_median: Option<f64>,
    pub p99_us_median: Option<f64>,
    pub rss_peak_kb: Option<u64>,
    pub successful_runs: usize,
    pub total_runs: usize,
}

pub fn median(values: &[f64]) -> Option<f64> {
    let mut finite: Vec<f64> = values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .collect();
    if finite.is_empty() {
        return None;
    }
    finite.sort_by(|left, right| left.total_cmp(right));
    let middle = finite.len() / 2;
    if finite.len().is_multiple_of(2) {
        Some((finite[middle - 1] + finite[middle]) / 2.0)
    } else {
        Some(finite[middle])
    }
}

pub fn min_max(values: &[f64]) -> Option<(f64, f64)> {
    let mut finite = values.iter().copied().filter(|value| value.is_finite());
    let first = finite.next()?;
    let mut minimum = first;
    let mut maximum = first;
    for value in finite {
        minimum = minimum.min(value);
        maximum = maximum.max(value);
    }
    Some((minimum, maximum))
}

fn collect(values: impl Iterator<Item = Option<f64>>) -> Vec<f64> {
    values.flatten().filter(|value| value.is_finite()).collect()
}

pub fn summarize(runs: &[RunSample]) -> Summary {
    let rps = collect(runs.iter().map(|run| run.rps));
    let p50 = collect(runs.iter().map(|run| run.p50_us));
    let p99 = collect(runs.iter().map(|run| run.p99_us));
    let peak = runs.iter().filter_map(|run| run.rss_peak_kb).max();
    let (rps_min, rps_max) = match min_max(&rps) {
        Some((minimum, maximum)) => (Some(minimum), Some(maximum)),
        None => (None, None),
    };
    Summary {
        rps_median: median(&rps),
        rps_min,
        rps_max,
        p50_us_median: median(&p50),
        p99_us_median: median(&p99),
        rss_peak_kb: peak,
        successful_runs: runs.iter().filter(|run| run.succeeded()).count(),
        total_runs: runs.len(),
    }
}
