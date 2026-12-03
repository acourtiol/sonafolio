use super::{SpeakerNotebook, review::profile_store, speaker_label, update_summary};
use crate::{
    Reader,
    appearance::{Language, colors, language},
    button,
    preferences::preference_file,
};
use gpui::{Context, PathPromptOptions, Role, div, prelude::*};
use localscribe_notebook::{QualifiedSpeakerName, SpeakerNameReview, SpeakerSource, TextChange};
use localscribe_speakers::{
    Analysis, EMBEDDING_METHOD, LocalSpeakers, TimeRange, overlapping_speech,
    profiles::VoiceSuggestion,
    qualification::{
        MINIMUM_SPEECH_MS, Policy, Rejection, Report, evaluate_file, load_report, save_report,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

#[derive(Default)]
pub(super) struct Panel {
    evaluation: Option<Evaluation>,
    check: Option<Arc<()>>,
    requested: bool,
    pub outcome: Option<Outcome>,
}

enum Evaluation {
    Missing,
    Ready(Arc<Report>),
    Rejected(Report, Rejection),
    Changed(Report),
    Unavailable(Report),
    Error,
}

pub(super) enum Outcome {
    Review(Box<PendingNames>),
    NoMatches,
    Changed,
    Unavailable,
}

pub(super) struct PendingNames {
    report: Arc<Report>,
    snapshot: SpeakerNameReview,
    proposals: Vec<Proposal>,
}

struct Proposal {
    name: QualifiedSpeakerName,
    selected: bool,
}

impl Panel {
    pub fn reset_review(&mut self) {
        self.requested = false;
        self.outcome = None;
    }

    pub fn take_request(&mut self) -> Option<Arc<Report>> {
        self.outcome = None;
        if std::mem::take(&mut self.requested)
            && let Some(Evaluation::Ready(report)) = &self.evaluation
        {
            return Some(Arc::clone(report));
        }
        None
    }
}

pub(super) struct CandidateSearch {
    report: Arc<Report>,
    policy: Policy,
    matches: BTreeMap<(SpeakerSource, u32), VoiceSuggestion>,
}

impl CandidateSearch {
    pub fn start(runtime: &LocalSpeakers, report: Arc<Report>) -> io::Result<Self> {
        let current = current_report(&report)?;
        let hash = runtime.embedding_model_sha256()?;
        let policy = Policy::new(current, profile_store()?.load()?, &hash, EMBEDDING_METHOD)
            .ok_or_else(qualification_changed)?;
        Ok(Self {
            report,
            policy,
            matches: BTreeMap::new(),
        })
    }

    pub fn add_track(
        &mut self,
        runtime: &LocalSpeakers,
        source: SpeakerSource,
        audio: &Path,
        analysis: &Analysis,
        cancelled: &AtomicBool,
    ) -> io::Result<()> {
        let Some(samples) = trials_for_track(analysis) else {
            return Err(io::Error::other(
                "The speaker helper returned no overlap evidence.",
            ));
        };
        if samples.is_empty() {
            return Ok(());
        }
        for (cluster, vector) in runtime.embed_many(audio, samples, cancelled)? {
            let Ok(cluster) = cluster.parse::<u32>() else {
                continue;
            };
            if let Some(person) = self.policy.suggest(&vector, false, MINIMUM_SPEECH_MS) {
                self.matches.insert((source, cluster), person);
            }
        }
        Ok(())
    }

    pub fn finish(self, runtime: &LocalSpeakers, snapshot: Option<SpeakerNameReview>) -> Outcome {
        if CandidateSearch::start(runtime, Arc::clone(&self.report)).is_err() {
            return Outcome::Changed;
        }
        let Some(snapshot) = snapshot else {
            return Outcome::NoMatches;
        };
        let proposals = snapshot
            .fresh_clusters()
            .filter_map(|(source, cluster, key)| {
                let person = self.matches.get(&(source, cluster))?;
                Some(Proposal {
                    name: QualifiedSpeakerName {
                        cluster_key: key.to_owned(),
                        name: person.person_name.clone(),
                        person_id: person.person_id.clone(),
                        score: person.score,
                    },
                    selected: true,
                })
            })
            .collect::<Vec<_>>();
        if proposals.is_empty() {
            return Outcome::NoMatches;
        }
        Outcome::Review(Box::new(PendingNames {
            report: self.report,
            snapshot,
            proposals,
        }))
    }
}

fn trials_for_track(analysis: &Analysis) -> Option<BTreeMap<String, Vec<TimeRange>>> {
    let detector_overlap = analysis.detected_overlap.as_deref()?;
    if detector_overlap
        .iter()
        .any(|range| range.end_ms <= range.start_ms)
        || detector_overlap
            .windows(2)
            .any(|pair| pair[0].end_ms > pair[1].start_ms)
    {
        return None;
    }
    let final_overlap = overlapping_speech(&analysis.spans);
    let mut ranges: BTreeMap<u32, Vec<TimeRange>> = BTreeMap::new();
    let mut ambiguous = BTreeSet::new();
    for span in &analysis.spans {
        if span.end_ms <= span.start_ms {
            continue;
        }
        if [detector_overlap, final_overlap.as_slice()]
            .into_iter()
            .any(|overlaps| {
                let at = overlaps.partition_point(|range| range.end_ms <= span.start_ms);
                overlaps
                    .get(at)
                    .is_some_and(|range| range.start_ms < span.end_ms)
            })
        {
            ambiguous.insert(span.cluster);
        }
        ranges.entry(span.cluster).or_default().push(TimeRange {
            start_ms: span.start_ms,
            end_ms: span.end_ms,
        });
    }
    Some(
        ranges
            .into_iter()
            .filter_map(|(cluster, mut ranges)| {
                if ambiguous.contains(&cluster) {
                    return None;
                }
                ranges.sort_unstable_by_key(|range| (range.start_ms, range.end_ms));
                let mut merged: Vec<TimeRange> = Vec::new();
                for range in ranges {
                    if let Some(last) = merged
                        .last_mut()
                        .filter(|last| range.start_ms <= last.end_ms)
                    {
                        last.end_ms = last.end_ms.max(range.end_ms);
                    } else {
                        merged.push(range);
                    }
                }
                let speech_ms = merged
                    .iter()
                    .map(|range| range.end_ms - range.start_ms)
                    .sum::<u64>();
                (speech_ms >= MINIMUM_SPEECH_MS).then(|| (cluster.to_string(), merged))
            })
            .collect(),
    )
}

fn report_path() -> io::Result<PathBuf> {
    preference_file()
        .as_deref()
        .and_then(Path::parent)
        .map(|dir| dir.join("voice-match-qualification.json"))
        .ok_or_else(|| io::Error::other("Could not locate the voice evaluation folder."))
}

fn qualification_changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "The voice evaluation or saved voices changed.",
    )
}

pub(crate) fn evaluate_voices(dataset: &Path, destination: &Path) -> i32 {
    let result = evaluate_file(dataset).and_then(|report| {
        if report_path().is_ok_and(|path| path == destination) {
            profile_store()?.with_registry(|_| save_report(&report, destination))?;
        } else {
            save_report(&report, destination)?;
        }
        Ok(report)
    });
    match result {
        Ok(report) => {
            println!(
                "Precision {:.2}%, recall {:.2}%, 95% precision lower bound {:.2}%.",
                report.precision() * 100.0,
                report.recall() * 100.0,
                report.precision_lower_bound() * 100.0,
            );
            if let Some(reason) = report.rejection() {
                println!("{}", rejection_label(reason, Language::English));
                2
            } else {
                println!("Qualified for the evaluated model and saved voices.");
                0
            }
        }
        Err(error) => {
            eprintln!("Could not evaluate voices. {error}");
            1
        }
    }
}

fn current_report(expected: &Report) -> io::Result<Report> {
    load_report(&report_path()?)?
        .filter(|report| report == expected)
        .ok_or_else(qualification_changed)
}

fn check_evaluation() -> io::Result<Evaluation> {
    let Some(report) = load_report(&report_path()?)? else {
        return Ok(Evaluation::Missing);
    };
    if let Some(reason) = report.rejection() {
        return Ok(Evaluation::Rejected(report, reason));
    }
    let hash = LocalSpeakers::discover().and_then(|runtime| runtime.embedding_model_sha256());
    let Ok(hash) = hash else {
        return Ok(Evaluation::Unavailable(report));
    };
    let registry = profile_store()?.load()?;
    if Policy::new(report.clone(), registry, &hash, EMBEDDING_METHOD).is_some() {
        Ok(Evaluation::Ready(Arc::new(report)))
    } else {
        Ok(Evaluation::Changed(report))
    }
}

fn rejection_label(reason: Rejection, locale: Language) -> &'static str {
    match reason {
        Rejection::InvalidOrIncomplete | Rejection::InconsistentCounts => locale.pick(
            "The evaluation report is incomplete or invalid.",
            "Le rapport d’évaluation est incomplet ou non valide.",
        ),
        Rejection::InsufficientHoldout => locale.pick(
            "The evaluation needs more independent labelled samples.",
            "L’évaluation nécessite davantage d’échantillons annotés indépendants.",
        ),
        Rejection::MetricsBelowPolicy => locale.pick(
            "The measured accuracy did not meet the requirements for name proposals.",
            "La qualité mesurée est insuffisante pour proposer des noms.",
        ),
    }
}

fn detail(status: Option<&Evaluation>, locale: Language) -> String {
    let (heading, report) = match status {
        None => (
            locale.pick(
                "Checking speaker name evaluation…",
                "Vérification de l’évaluation vocale…",
            ),
            None,
        ),
        Some(Evaluation::Missing) => (
            locale.pick(
                "Evaluate a labelled dataset to enable reviewed name proposals.",
                "Évaluez un jeu de données annoté pour proposer des noms à vérifier.",
            ),
            None,
        ),
        Some(Evaluation::Ready(report)) => (
            locale.pick(
                "Evaluation passed for the current model and saved voices.",
                "Évaluation réussie pour le modèle et les voix mémorisées actuels.",
            ),
            Some(report.as_ref()),
        ),
        Some(Evaluation::Rejected(report, reason)) => {
            (rejection_label(*reason, locale), Some(report))
        }
        Some(Evaluation::Changed(report)) => (
            locale.pick(
                "Evaluate again for the current speaker model and saved voices.",
                "Relancez l’évaluation pour le modèle et les voix actuellement utilisés.",
            ),
            Some(report),
        ),
        Some(Evaluation::Unavailable(report)) => (
            locale.pick(
                "The local speaker engine is required to use this evaluation.",
                "Le moteur local de détection est requis pour utiliser cette évaluation.",
            ),
            Some(report),
        ),
        Some(Evaluation::Error) => (
            locale.pick(
                "The speaker name evaluation could not be opened.",
                "Impossible d’ouvrir l’évaluation vocale.",
            ),
            None,
        ),
    };
    let Some(report) = report else {
        return heading.to_owned();
    };
    let precision = format!("{:.1}", report.precision() * 100.0);
    let recall = format!("{:.1}", report.recall() * 100.0);
    match locale {
        Language::English => format!("{heading} Precision {precision}%, recall {recall}%."),
        Language::French => format!(
            "{heading} Précision {} %, rappel {} %.",
            precision.replace('.', ","),
            recall.replace('.', ",")
        ),
    }
}

impl Reader {
    pub(super) fn check_voice_evaluation(&mut self, cx: &mut Context<Self>) {
        let check = Arc::new(());
        self.speakers.qualification.check = Some(Arc::clone(&check));
        self.speakers.qualification.evaluation = None;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx.background_spawn(async { check_evaluation() }).await;
            _ = reader.update(cx, |reader, cx| {
                let panel = &mut reader.speakers.qualification;
                if panel
                    .check
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &check))
                {
                    panel.check = None;
                    panel.evaluation = Some(result.unwrap_or(Evaluation::Error));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn render_qualified_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = &self.speakers.qualification;
        let locale = language(cx);
        let message = detail(panel.evaluation.as_ref(), locale);
        div().id("speaker-name-evaluation").flex().flex_col().gap_2()
            .child(div().id("speaker-evaluation-heading").role(Role::Heading).aria_level(4)
                .aria_label(locale.pick("Speaker name evaluation", "Évaluation des noms d’intervenants"))
                .child(locale.pick("Speaker name evaluation", "Évaluation des noms d’intervenants")))
            .child(div().id("speaker-evaluation-status").role(Role::Status).aria_label(message.clone()).child(message))
            .child(div().text_sm().child(locale.pick(
                "Use a labelled JSON file with recordings separate from your saved voice samples.",
                "Utilisez un fichier JSON annoté dont les enregistrements sont distincts des échantillons mémorisés.",
            )))
            .child(div().flex().flex_wrap().gap_2()
                .child(button("evaluate-labelled-voices",
                    locale.pick("Evaluate labelled voices…", "Évaluer des voix annotées…").into(),
                    Self::choose_voice_evaluation,
                    cx))
                .when(panel.evaluation.as_ref().is_some_and(|value| !matches!(value, Evaluation::Missing)), |actions| {
                    actions.child(button("clear-voice-evaluation",
                        locale.pick("Clear evaluation", "Effacer l’évaluation").into(),
                        Self::clear_voice_evaluation,
                        cx))
                }))
    }

    fn choose_voice_evaluation(&mut self, cx: &mut Context<Self>) {
        if self.loading || !self.settings_open {
            return;
        }
        let locale = language(cx);
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(
                locale
                    .pick(
                        "Choose a labelled voice dataset",
                        "Choisir un jeu de voix annoté",
                    )
                    .into(),
            ),
        });
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = match choice.await {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        cx.background_spawn(async move {
                            let report = evaluate_file(&path)?;
                            profile_store()?
                                .with_registry(|_| save_report(&report, &report_path()?))?;
                            Ok(true)
                        })
                        .await
                    } else {
                        Ok(false)
                    }
                }
                Ok(Ok(None)) => Ok(false),
                _ => Err(io::Error::other("The voice dataset could not be opened.")),
            };
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                match result {
                    Ok(true) => {
                        reader.speakers.qualification.reset_review();
                        reader.check_voice_evaluation(cx);
                    }
                    Ok(false) => {}
                    Err(error) => {
                        reader.status = locale.pick(
                            format!("Could not evaluate these voices. {error}"),
                            "Impossible d’évaluer ces voix. Vérifiez le fichier annoté.".into(),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_voice_evaluation(&mut self, cx: &mut Context<Self>) {
        if self.loading || !self.settings_open {
            return;
        }
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async {
                    profile_store()?.with_registry(|_| match fs::remove_file(report_path()?) {
                        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                        result => result,
                    })
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                if result.is_ok() {
                    reader.speakers.qualification.reset_review();
                    reader.check_voice_evaluation(cx);
                } else {
                    reader.status = language(cx)
                        .pick(
                            "Could not clear the evaluation.",
                            "Impossible d’effacer l’évaluation.",
                        )
                        .into();
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_qualified_option(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = &self.speakers.qualification;
        let locale = language(cx);
        div().flex().when(
            matches!(panel.evaluation, Some(Evaluation::Ready(_))),
            |row| {
                row.child(button(
                    "propose-qualified-voice-names",
                    if panel.requested {
                        locale.pick(
                            "✓ Propose evaluated names for this run",
                            "✓ Proposer des noms évalués pour cette analyse",
                        )
                    } else {
                        locale.pick(
                            "Propose evaluated names for this run",
                            "Proposer des noms évalués pour cette analyse",
                        )
                    }
                    .into(),
                    |reader, cx| {
                        let panel = &mut reader.speakers.qualification;
                        panel.requested = !panel.requested;
                        cx.notify();
                    },
                    cx,
                ))
            },
        )
    }

    pub(super) fn render_qualified_review(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let mut panel = div().flex().flex_col().gap_2();
        let Some(outcome) = &self.speakers.qualification.outcome else {
            return panel;
        };
        let review = match outcome {
            Outcome::Review(review) => review,
            other => {
                let message = match other {
                    Outcome::NoMatches => locale.pick("No new names met the evaluation for this recording.", "Aucun nouveau nom ne répond aux critères pour cet enregistrement."),
                    Outcome::Changed => locale.pick("The evaluation or saved voices changed. Review them before trying again.", "L’évaluation ou les voix mémorisées ont changé. Vérifiez-les avant de réessayer."),
                    Outcome::Unavailable => locale.pick("The speaker engine could not propose evaluated names for this recording.", "Le moteur n’a pas pu proposer de noms évalués pour cet enregistrement."),
                    Outcome::Review(_) => unreachable!(),
                };
                return panel.child(
                    div()
                        .id("qualified-name-outcome")
                        .role(Role::Status)
                        .aria_label(message)
                        .child(message),
                );
            }
        };
        let heading = locale.pick(
            "Review proposed speaker names",
            "Vérifier les noms proposés",
        );
        panel = panel.bg(colors(cx).surface).p_3().rounded_md().child(
            div()
                .id("qualified-name-review")
                .role(Role::Heading)
                .aria_level(3)
                .aria_label(heading)
                .child(heading),
        );
        for (index, proposal) in review.proposals.iter().enumerate() {
            let key = &proposal.name.cluster_key;
            let row = self.notebook.as_ref().and_then(|book| {
                book.transcript
                    .iter()
                    .find(|row| row.cluster_key.as_ref() == Some(key))
            });
            let label = row.map_or_else(|| key.clone(), |row| speaker_label(row, locale));
            let name = &proposal.name.name;
            let named = format!("{label} → {name}");
            let choice = if proposal.selected {
                format!("✓ {named}")
            } else {
                named
            };
            let mut item = div().flex().gap_2().items_center().child(button(
                ("choose-qualified-voice", index),
                choice,
                move |reader, cx| {
                    if let Some(Outcome::Review(review)) =
                        &mut reader.speakers.qualification.outcome
                        && let Some(proposal) = review.proposals.get_mut(index)
                    {
                        proposal.selected = !proposal.selected;
                        cx.notify();
                    }
                },
                cx,
            ));
            if let Some(row) = row {
                let (seq, part) = (row.seq, row.part_index);
                item = item.child(button(
                    ("sample-qualified-voice", index),
                    locale
                        .pick("Show transcript line", "Afficher la ligne")
                        .into(),
                    move |reader, cx| {
                        if let Some(row) = reader.notebook.as_ref().and_then(|book| {
                            book.transcript
                                .iter()
                                .position(|row| row.seq == seq && row.part_index == part)
                        }) {
                            reader.focus_transcript_row(row, cx);
                        }
                    },
                    cx,
                ));
            }
            panel = panel.child(item);
        }
        panel.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .when(
                    review.proposals.iter().any(|proposal| proposal.selected),
                    |actions| {
                        actions.child(button(
                            "save-qualified-voice-names",
                            locale
                                .pick("Save selected names", "Enregistrer les noms sélectionnés")
                                .into(),
                            Self::confirm_qualified_names,
                            cx,
                        ))
                    },
                )
                .child(button(
                    "dismiss-qualified-names",
                    locale
                        .pick("Dismiss proposals", "Ignorer les propositions")
                        .into(),
                    |reader, cx| {
                        reader.speakers.qualification.outcome = None;
                        reader.find_saved_voices(cx);
                        cx.notify();
                    },
                    cx,
                )),
        )
    }

    fn confirm_qualified_names(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.editing_notebook() {
            return;
        }
        let Some(notebook) = self.speaker_notebook() else {
            return;
        };
        let Some(Outcome::Review(review)) = self.speakers.qualification.outcome.take() else {
            return;
        };
        self.speakers.review.cancel_suggestions();
        self.loading = true;
        self.status.clear();
        cx.notify();
        let visible = notebook.clone();
        cx.spawn(async move |reader, cx| {
            let result = cx.background_spawn(async move { save_names(&notebook, *review) }).await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                let locale = language(cx);
                match result {
                    Ok(change) => {
                        if reader.speaker_notebook().as_ref() == Some(&visible) {
                            reader.notebook = Some(change.notebook);
                            reader.find_saved_voices(cx);
                        }
                        reader.status = locale.pick("Speaker names saved.", "Noms des intervenants enregistrés.").into();
                        if let Some(warning) = change.warning {
                            reader.status.push(' ');
                            reader.status.push_str(&warning);
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        reader.status = locale.pick(
                            "The notebook, evaluation, or saved voices changed. Run a fresh speaker review.",
                            "Le carnet, l’évaluation ou les voix mémorisées ont changé. Relancez l’analyse des intervenants.",
                        ).into();
                        reader.check_voice_evaluation(cx);
                    }
                    Err(_) => {
                        reader.status = locale.pick("Could not save the selected names.", "Impossible d’enregistrer les noms sélectionnés.").into();
                    }
                }
                cx.notify();
            });
        }).detach();
    }
}

fn save_names(notebook: &SpeakerNotebook, review: PendingNames) -> io::Result<TextChange> {
    let names = review
        .proposals
        .into_iter()
        .filter(|proposal| proposal.selected)
        .map(|proposal| proposal.name)
        .collect::<Vec<_>>();
    let hash = LocalSpeakers::discover()?.embedding_model_sha256()?;
    let mut change = profile_store()?.with_registry(|registry| {
        let report = current_report(&review.report)?;
        let policy = Policy::new(report, registry, &hash, EMBEDDING_METHOD)
            .ok_or_else(qualification_changed)?;
        review
            .snapshot
            .save_names(&names, &policy.report().dataset_sha256)
    })?;
    update_summary(&mut change, &notebook.path, &notebook.version);
    Ok(change)
}

#[cfg(test)]
mod tests {
    use super::*;
    use localscribe_speakers::SpeakerSpan;

    #[test]
    fn qualified_trials_require_fresh_overlap_evidence_and_count_distinct_speech() {
        let span = |start_ms, end_ms, cluster| SpeakerSpan {
            start_ms,
            end_ms,
            cluster,
        };
        let mut analysis = Analysis {
            spans: vec![
                span(0, 1000, 0),
                span(500, 1400, 0),
                span(2000, 4200, 1),
                span(5000, 7200, 2),
                span(6000, 6400, 3),
                span(8000, 10500, 4),
            ],
            detected_overlap: None,
        };
        assert!(trials_for_track(&analysis).is_none());
        analysis.detected_overlap = Some(vec![TimeRange {
            start_ms: 8200,
            end_ms: 8300,
        }]);
        let trials = trials_for_track(&analysis).unwrap();
        assert_eq!(trials.into_keys().collect::<Vec<_>>(), ["1"]);
        analysis.detected_overlap.as_mut().unwrap().push(TimeRange {
            start_ms: 100,
            end_ms: 150,
        });
        assert!(trials_for_track(&analysis).is_none());
    }
}
