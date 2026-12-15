# Agent evals

These scripts compare several models on small coding tasks in Arko. They score each run from its saved session. The scores show whether the task succeeded, how long it took, which tools the agent used, and which moves it wasted.

Each run starts with a fresh copy of `project/`. The sample project is a Python spending tracker called `tally` with a `unittest` suite and no dependencies. `tasks.py` defines a prompt and a check for each task:

| Task | What it asks | Index of the copy |
|---|---|---|
| `settings` | change two values in `settings.toml` | no |
| `failing-test` | find why a test fails and fix the code | yes |
| `question` | which rule wins when several match, and which function decides | no |
| `rename` | rename a function everywhere | yes |
| `feature` | add a `--category` option with a test | no |
| `split` | add `report --json` and an `export` command, with tests | yes |
| `delegate` | assign each of the same two features to a worker | yes |

Tasks without an index of the copy still list an unrelated index, so the agent sees "None of them covers the working directory".

## Running

Build the binary you want to measure and copy it somewhere a later build won't overwrite it. Set `VOYAGE_API_KEY` in the environment for both `arko index` and `evals/run.py`. Index an unrelated project in a template `ARKO_HOME`, then run a batch:

```
cp target/release/arko ~/evals/bin/arko
ARKO_HOME=~/evals/template-home arko index create ~/evals/decoy/some-project

python3 evals/run.py --arko ~/evals/bin/arko --template-home ~/evals/template-home \
    --out ~/evals/runs --batch base --runs 3 \
    --models cc:claude-haiku-5-5,cc:opus,luna,astra --arko-arg=--text-replies
```

Use `--tasks` to select tasks. `--arko-arg` passes an argument to Arko before `-p`. Repeat it to pass more arguments. For the `delegate` task, pass `--worker-model` through `--arko-arg`.

Each run has its own `ARKO_HOME` under the batch folder to keep the session and indexes separate from yours. Rerunning a batch skips completed runs.

## Scoring

```
python3 evals/score.py ~/evals/runs/base                  # tables by model, task, and tier
python3 evals/score.py --failures ~/evals/runs/base       # also each run that failed or wasted moves
python3 evals/score.py --show ~/evals/runs/base/rename/luna-2   # one run's transcript
```

The tables show successes by model and task, median wall time, tool calls, failed calls, wasted moves, turns that ended early, and token counts. Wasted moves are disk searches, index searches that no index covers, shell edits, repeated file reads, and unrequested changes.

`score.py` writes the details of each run to `scores.jsonl` in the batch folder.
