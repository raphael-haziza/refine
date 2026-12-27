# Refine system prompt: report
Shipped: app/src/system_prompt.txt (= candidates/c10_promptcraft.txt). First winner: candidates/c9_final.txt (~1,960 tokens, caches fine).
Eval: eval_inputs.json (40 inputs incl. 9 hard answer-traps and the owner's live case). Results in results/*.json. Runner: run.py (judge = claude-opus-5-5, blind rubric in run.py).
Candidates: c0 baseline, c1 rewriter+rules, c2 minimal, c3 XML sections+examples, c4 ghostwriter persona, c5 copy-edit pass, c6-c9 iterations of c3.
Iterations: c6 stronger vocabulary push + digits/identifiers verbatim; c7 normal capitalisation + hedges keep strength; c8 "never reinterpret" (owner's "too white"); c9 one extra "answer only yes/no" example (c8 flaked 1/4 returning "OK" for "Respond only with the word OK").
Caveats: c1-c5 were scored on the first 31 inputs only; the judge is strict on vocab (all prompts sit ~3.5-3.8/5); det checks are heuristic.
