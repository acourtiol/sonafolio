# Meeting assistant qualification

Desktop 0.1.5 uses separate writing instructions for summaries, recap drafts, meeting preparation and questions. The shared system message identifies meeting material as evidence. The writing guidance draws on the English humanizer and the French adaptation at its November 14, 2026 main revision. It favors the reader’s question, concrete wording, idiomatic French and intact source quotations. [English source](https://github.com/blader/humanizer/blob/a32f24407364c74c812b43c15926d638bee1e072/SKILL.md) · [French source, v2.1.0](https://github.com/ferr079/humanizer-fr/blob/a6230b933399be93c088e611fefa72715377f2f9/SKILL.md)

| Workflow | Evidence and checks |
| --- | --- |
| Summary | Small meetings use one generation. Long meetings produce chronological working notes before the final summary. The input budget reserves space for the task, system message and output. |
| Recap | The draft uses private notes, marked moments, speech and available slide text. Saved actions carry their owner and completion state. Source times in the draft must belong to selected evidence. |
| Meeting preparation | The invitation and up to three selected notebooks supply the brief. An annotated meeting can contribute both notes and speech. The app checks source labels before accepting the brief. |
| Questions | Follow-ups can reuse prior user questions and find current transcript rows for previously cited passages. Citations are checked against the selected transcript. The check establishes that the quotation occurs there. The reader can open the source to judge the interpretation. |

## Reproduce the model check

Set `LOCALSCRIBE_TEST_ASSISTANT_EXE` to an installed llama.cpp runtime and `LOCALSCRIBE_TEST_ASSISTANT_MODEL` to a local instruction-tuned GGUF file. Run the tests on synthetic notebooks.

```sh
cargo test --locked -p localscribe-assistant --test writing_quality -- --ignored --nocapture
cargo test --locked -p localscribe-assistant --test calendar_prep -- --ignored --nocapture
```

The pilot used Gemma 4 12B Q4_0 and the installed Windows Vulkan runtime. The Atlas fixture includes a superseded date, a tentative budget, an accepted action and an unassigned rollout. It switches question languages mid-thread and asks about a bank mentioned nowhere in the meeting. The Boréalys fixture places the budget in private notes and the confirmed delivery date only in speech. The preparation questions must leave room for the promised action to remain unfinished. These fixtures exercise specific failure modes. Broader quality estimates require a larger set of meetings and human review.
