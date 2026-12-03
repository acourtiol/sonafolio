use localscribe_speakers::TimeRange;
use std::collections::BTreeMap;

const RELIABLE_SPEECH_MS: u64 = 1_000;
const MAX_AUTOMATIC_SPEAKERS: usize = 6;
const MIN_SILHOUETTE: f64 = 0.20;
const MAX_ITERATIONS: usize = 200;

struct Point {
    vector: Vec<f64>,
    weight: f64,
}

struct Fit {
    assignment: Vec<usize>,
    centroids: Vec<Vec<f64>>,
}

struct ClusterSums {
    weight: f64,
    vector: Vec<f64>,
}

pub fn cluster(ranges: &[TimeRange], embeddings: &[Vec<f32>], forced: Option<u32>) -> Vec<u32> {
    let points: Vec<_> = ranges
        .iter()
        .zip(embeddings)
        .map(|(range, embedding)| {
            unit(embedding.iter().copied().map(f64::from).collect()).map(|vector| Point {
                vector,
                weight: (range.end_ms - range.start_ms) as f64 / 1000.0,
            })
        })
        .collect();
    let available: Vec<_> = points
        .iter()
        .enumerate()
        .filter_map(|(index, point)| point.as_ref().map(|point| (index, point)))
        .collect();
    if available.is_empty() {
        return vec![0; ranges.len()];
    }

    let mut reliable: Vec<_> = available
        .iter()
        .copied()
        .filter(|(index, _)| ranges[*index].end_ms - ranges[*index].start_ms >= RELIABLE_SPEECH_MS)
        .collect();
    if reliable.len() < forced.unwrap_or(2).max(2) as usize {
        reliable = available;
    }
    let fit_points: Vec<_> = reliable.iter().map(|(_, point)| *point).collect();
    let fit = match forced {
        Some(count) => fit(&fit_points, (count as usize).clamp(1, reliable.len())),
        None => automatically_fit(&fit_points),
    };

    let mut assignments = vec![None; ranges.len()];
    for (record, label) in reliable.iter().zip(fit.assignment) {
        assignments[record.0] = Some(label);
    }
    for (index, point) in points.iter().enumerate() {
        if assignments[index].is_some() {
            continue;
        }
        assignments[index] = if let Some(point) = point {
            Some(nearest(&point.vector, &fit.centroids))
        } else {
            // Embeddings too short for CAM++ still have a real segmentation boundary.
            let midpoint = ranges[index].start_ms.midpoint(ranges[index].end_ms);
            let closest = reliable
                .iter()
                .map(|(index, _)| *index)
                .min_by_key(|index| {
                    ranges[*index]
                        .start_ms
                        .midpoint(ranges[*index].end_ms)
                        .abs_diff(midpoint)
                })
                .expect("at least one usable segment");
            assignments[closest]
        };
    }
    // The boundary list is chronological. Make numbering deterministic by first appearance.
    let mut consecutive = BTreeMap::new();
    assignments
        .into_iter()
        .map(|old| {
            let next = consecutive.len() as u32;
            *consecutive.entry(old).or_insert(next)
        })
        .collect()
}

fn automatically_fit(points: &[&Point]) -> Fit {
    let mut best: Option<(f64, Fit)> = None;
    for count in 2..=MAX_AUTOMATIC_SPEAKERS.min(points.len()) {
        let candidate = fit(points, count);
        let score = silhouette(points, &candidate.assignment, count);
        if best.as_ref().is_none_or(|(best, _)| score > *best) {
            best = Some((score, candidate));
        }
    }
    match best {
        Some((score, fit)) if score >= MIN_SILHOUETTE => fit,
        _ => fit(points, 1),
    }
}

fn fit(points: &[&Point], count: usize) -> Fit {
    let seed = first_max((0..points.len()).map(|index| (index, points[index].weight)));
    let mut centroids = vec![points[seed].vector.clone()];
    while centroids.len() < count {
        let farthest = first_max(points.iter().enumerate().map(|(index, point)| {
            let distance = centroids
                .iter()
                .map(|centroid| cosine_distance(&point.vector, centroid))
                .fold(f64::INFINITY, f64::min);
            (index, distance)
        }));
        centroids.push(points[farthest].vector.clone());
    }
    let mut assignment = vec![usize::MAX; points.len()];
    for _ in 0..MAX_ITERATIONS {
        let next: Vec<_> = points
            .iter()
            .map(|point| nearest(&point.vector, &centroids))
            .collect();
        if next == assignment {
            break;
        }
        assignment = next;
        for (cluster, sums) in cluster_sums(points, &assignment, count)
            .into_iter()
            .enumerate()
        {
            if sums.weight == 0.0 {
                let farthest = first_max(points.iter().enumerate().map(|(index, point)| {
                    let distance = cosine_distance(&point.vector, &centroids[assignment[index]]);
                    (index, distance)
                }));
                centroids[cluster] = points[farthest].vector.clone();
            } else if let Some(center) = unit(sums.vector) {
                centroids[cluster] = center;
            }
        }
    }
    Fit {
        assignment,
        centroids,
    }
}

fn silhouette(points: &[&Point], assignment: &[usize], count: usize) -> f64 {
    let sums = cluster_sums(points, assignment, count);
    let total_weight: f64 = points.iter().map(|point| point.weight).sum();
    let mut total_score = 0.0;
    // A weighted mean of pairwise cosine distances among unit vectors is the distance
    // to their weighted sum divided by their weight. Computing with the sums is exact
    // up to rounding and avoids a quadratic walk over all pairs.
    for (point, &own) in points.iter().zip(assignment) {
        let own_weight = sums[own].weight - point.weight;
        if own_weight <= 0.0 {
            continue; // singleton clusters contribute a zero score
        }
        let own_cosine = (dot(&point.vector, &sums[own].vector)
            - point.weight * dot(&point.vector, &point.vector))
            / own_weight;
        let within = (1.0 - own_cosine).clamp(0.0, 2.0);
        let between = sums
            .iter()
            .enumerate()
            .filter(|(index, sum)| *index != own && sum.weight > 0.0)
            .map(|(_, sum)| (1.0 - dot(&point.vector, &sum.vector) / sum.weight).clamp(0.0, 2.0))
            .fold(f64::INFINITY, f64::min);
        if between.is_finite() && within.max(between) > f64::EPSILON {
            total_score += point.weight * (between - within) / between.max(within);
        }
    }
    total_score / total_weight
}

fn cluster_sums(points: &[&Point], assignment: &[usize], count: usize) -> Vec<ClusterSums> {
    let mut sums = (0..count)
        .map(|_| ClusterSums {
            weight: 0.0,
            vector: vec![0.0; points[0].vector.len()],
        })
        .collect::<Vec<_>>();
    for (point, &cluster) in points.iter().zip(assignment) {
        let sum = &mut sums[cluster];
        sum.weight += point.weight;
        for (value, weighted) in point.vector.iter().zip(&mut sum.vector) {
            *weighted += *value * point.weight;
        }
    }
    sums
}

fn first_max(scores: impl Iterator<Item = (usize, f64)>) -> usize {
    let mut best = (0, f64::NEG_INFINITY);
    for score in scores {
        if score.1 > best.1 {
            best = score;
        }
    }
    best.0
}

fn nearest(vector: &[f64], centroids: &[Vec<f64>]) -> usize {
    first_max(
        centroids
            .iter()
            .enumerate()
            .map(|(index, centroid)| (index, -cosine_distance(vector, centroid))),
    )
}

fn cosine_distance(a: &[f64], b: &[f64]) -> f64 {
    1.0 - dot(a, b).clamp(-1.0, 1.0)
}

fn unit(mut vector: Vec<f64>) -> Option<Vec<f64>> {
    let norm = dot(&vector, &vector).sqrt();
    if norm <= 0.0 || !norm.is_finite() {
        return None;
    }
    for value in &mut vector {
        *value /= norm;
    }
    Some(vector)
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_alternating_speakers_and_attaches_short_ranges() {
        let ranges = (0..5)
            .map(|index| TimeRange {
                start_ms: index * 3_000,
                end_ms: index * 3_000 + if index == 4 { 250 } else { 1_800 },
            })
            .collect::<Vec<_>>();
        let vectors = vec![
            vec![1.0, 0.0],
            vec![0.0, 1.0],
            vec![0.95, 0.05],
            vec![0.05, 0.95],
            vec![],
        ];
        assert_eq!(cluster(&ranges, &vectors, None), vec![0, 1, 0, 1, 1]);
        assert_eq!(cluster(&ranges, &vectors, Some(1)), vec![0; 5]);
    }

    #[test]
    fn auto_keeps_identical_vectors_as_one_voice() {
        let ranges = [TimeRange {
            start_ms: 0,
            end_ms: 1_200,
        }; 4];
        let vector = vec![0.1, 0.8, 0.5];
        assert_eq!(
            cluster(
                &ranges,
                &[vector.clone(), vector.clone(), vector.clone(), vector],
                None
            ),
            vec![0; 4]
        );
    }
}
