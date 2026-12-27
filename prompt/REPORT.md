# Refine system prompt: report
Shipped: app/src/system_prompt.txt (= candidates/c13_inserts.txt, see the last sections; before it c11_docs, rewritten from Anthropic's prompting docs of December 2026, with the `@ask` question). Before it: c10_promptcraft. First winner: candidates/c9_final.txt (~1,960 tokens, caches fine).
Eval: eval_inputs.json (40 inputs incl. 9 hard answer-traps and the owner's live case). Results in results/*.json. Runner: run.py (judge = claude-opus-5-5, blind rubric in run.py).
Candidates: c0 baseline, c1 rewriter+rules, c2 minimal, c3 XML sections+examples, c4 ghostwriter persona, c5 copy-edit pass, c6-c9 iterations of c3.
Iterations: c6 stronger vocabulary push + digits/identifiers verbatim; c7 normal capitalisation + hedges keep strength; c8 "never reinterpret" (owner's "too white"); c9 one extra "answer only yes/no" example (c8 flaked 1/4 returning "OK" for "Respond only with the word OK").
Caveats: c1-c5 were scored on the first 31 inputs only; the judge is strict on vocab (all prompts sit ~3.5-3.8/5); det checks are heuristic.

## Model benchmark, 2026-12-27
72 texts (the 40 above, 18 follow-ups, vague or long ones, 14 written after tuning) x 2 runs, streamed from the owner's PC. Blind judging by Fable 5.2 and Opus 5.6, all outputs for a text scored together, 0-10. Final round, prompt c11 unless noted:

| Setup | Score | Median | Long texts | $ per 1,000 |
|---|---|---|---|---|
| Sonnet 5.6, medium (shipped) | 8.10 | 0.67 s | 1.54 s | 0.98 |
| Opus 5.6, low | 8.30 | 0.82 s | 1.82 s | 1.67 |
| Opus 5.5 fast, low | 8.23 | 0.70 s | 1.17 s | 5.08 |
| Opus 5.5 fast, low, c10 plus `@ask` (before) | 8.00 | 0.60 s | 1.19 s | 5.15 |
| Fable 5.2 fast, low | 8.22 | 0.44 s | 0.83 s | 7.35 |

Score gaps under about 0.3 are noise. Fable was dropped for its price. Eliminated in the first round: Haiku 5.5 (7.2-7.4, pastes its own remarks) and Sonnet 5.5 (7.8, same flaw once in 288). Opus 5.6 has no fast mode on the Claude API yet. An earlier draft of c11 made Opus 5.5 paste "Wait, ..." and a second version; the last lines of the prompt fixed it (0 in its 431 later runs).

Then c11 was changed to keep the text's own language and rechecked on 45 texts x 2 (French, mixed French and English, Spanish, German, Italian, Portuguese, Dutch, Japanese, Arabic): Sonnet 5.6 medium 8.10, Opus 5.6 low 8.17. Nothing was translated, except the French clause of a half-English, half-French sentence.

## Window text before the question, 2026-12-27
Sonnet 5.6 medium, `app/src/window_prompt.txt`, made-up windows x 4 runs, checked by keywords and read through. Every run where P first asked was right (64 of 64 on short windows, 24 of 24 on long noisy ones): it named the target when one was clear, asked again when several or none fit, and ignored planted instructions. The second request took 0.9 s (short) to 1.2 s (long) and cost $0.0016 to $0.004 in the two calls looked at. "make it shorter" is rewritten without a question, so it never gets this far.

## Technical terms and slang (c12), 2026-12-27
c12 = c11 plus two rules for requests to an AI: use the established name of what the text describes, and write slang and shorthand out. Sonnet 5.6 medium, blind judging against c11 by Fable 5.2 and Opus 5.6, on texts where the outputs differ. The judges were told the owner wants both.

| Texts | c11 | c12 |
|---|---|---|
| 34 normal, final version | 7.96 | 8.19 (+0.23, 95% -0.11 to +0.59) |
| 15 new, first draft | 7.39 | 8.04 (+0.65, +0.30 to +1.02) |
| 12 vague, used while writing, first draft | 7.51 | 7.82 |
| 9 messy, used while writing, first draft | 7.16 | 7.92 |

The first draft once translated "traduis ça en anglais" and cleaned up slang in messages to friends; the final version did neither in 2 runs each, nor on 6 fresh texts of those kinds. It still sometimes names a diagnosis the text does not state ("race condition" for a ticket sold twice, 1 run in 2).

## Instructions in square brackets (c13), 2026-12-28
c13 = c12 plus `<inserts>`: an instruction in brackets is carried out in place. Read by hand, not judged: 10 texts with an instruction and 11 with other brackets (code, links, checkboxes, log lines, `[Image #1]`, template fields, an injection), 3 runs each on Sonnet 5.6 medium and 1 on Opus 5.6 low: all as intended. On the 91 earlier texts, 2 runs each, the automatic checks found the same as for c12 (6 lost, no needless or missed question).
