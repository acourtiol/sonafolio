# Meeting assistant review, 16 December 2026

This comparison uses publicly described workflows. Public feature pages do not establish which features customers use most. The review prioritizes losing as little of a meeting as possible, then finding and checking evidence later.

| Reference | Sonafolio workflow to check | Remaining checks |
| --- | --- | --- |
| [Granola](https://www.granola.ai/updates) | Write notes during capture, review a private recap and ask questions across meetings. | Compare answers with a human reference across recurring meetings with similar names. |
| [Otter](https://get.otter.ai/ai-meeting-agent/) | Live captions, speaker correction, action review and meeting prep. | Score overlapping voices, accents and late joins on a sustained call. |
| [Fathom](https://help.fathom.video/en/articles/3239425) | Use time-linked highlights, summaries and follow-up drafts. | Verify keyboard navigation and timestamp accuracy after edits and re-transcription. |
| [Hesper](https://github.com/Gbally/Hesper) and [LocalScribe](https://github.com/imnotwallace/LocalScribe) | Local recording, private transcripts and on-device inference. | Repeat device removal, sleep and resume on Windows and macOS. |
| [Meetily](https://github.com/Zackriya-Solutions/meetily) and [Speakr](https://github.com/murtaza-nasir/speakr) | Import audio, label speakers, search and summarize retained meetings. | Test long imports and mixed-language team discussions on native Debian and Fedora. |

## Privacy and recovery checks

1. After provisioning, disconnect the network. Start a meeting with retained audio and an unavailable speech model. Check the warning, meters, saved tracks and pending status. Restore the model locally. Check for a second version, speaker analysis and recap when enabled. Repeat with explicit audio-only capture, cancellation and transcript-only retention. None of these should silently enable retained audio or deferred processing.
2. Open **Audio output** after disconnecting a headset. Check the resumed time and channel levels. Verify the original files against their manifest before and after creating a new transcript.
3. Put identically titled documents with different unique phrases in two libraries. Prepare a brief for an available event, follow its page citations, then switch libraries and repeat. Check that the first phrase is absent. Repeat with selected meetings only. Calendar refresh and optional Drive transfers require connectivity. Keep MCP read-only and scoped to the granted collection.
4. Check the Chrome companion on real Meet and Teams calls in addition to the Chromium fixture. Check denial, tab closure and interruption during save. Test a new capture while a previous job is still waiting.

The local assistant retrieves bounded excerpts for each brief. It does not update model weights. Document retrieval searches up to two terms from the title and agenda and returns at most three local pages. The local index also ranks earlier passages, with semantic search when configured. Automatic cross-series matches contribute the matching passage. The user can choose specific notebooks instead. Image-only Office slides need a text source. Generic titles can miss relevant context. Verify the sources before relying on any generated conclusion.

## Release evidence

Use the [routing criteria](runtime-routing-decisions.md) and [benchmark commands](local-runtime-benchmarks.md) to separate measured behavior from hardware predictions. Exercise clean installs with only the required runtime packs, interrupted downloads and hash failures. Keep signed release publication separate from local preview validation. Local tests do not exercise GitHub runner availability, signing credentials or release upload permissions.

## Local checks on Apple M4 with 16 GB

The installed speaker helper used its persistent CAM++ stream with three seconds of 16 kHz mono audio per request. On the public pilot, three embeddings took 40–43 ms each after a 171 ms startup. During a separate concurrent build, synthetic voices A, B and A again with different wording took 58–107 ms per embedding. The two A samples scored 0.885 cosine similarity. Cross-voice pairs scored 0.227 and 0.163. These results exercise the helper and the separation margin for clean synthetic speech. They cannot establish accuracy for real conversations, overlap or a shared microphone.

The installed Metal assistant with Qwen3 4B Instruct 2507 Q4_K_M was exercised against the synthetic calendar and bilingual writing fixtures. Review the rendered drafts as well as test outcomes. One earlier draft cited the invitation for an amount supplied by the previous meeting. Meeting prep now supplies number and source pairs and checks references for whole numbers with four or more digits. A matching number alone cannot verify the claim. Smaller amounts, owners, dates, status and suggested questions need human review.
