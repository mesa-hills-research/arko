---
name: worker-choice
description: >
  How to choose a worker's model, effort, and billing. Load it before starting a worker or saving
  a worker profile.
license: MIT
---

# Choosing a worker

## Billing comes first

- Prefer a model on the user's plans whenever one can do the job. These include Claude Code's
  `cc:` models and OpenAI models on the ChatGPT login.
- Use a model billed per token (an API key, OpenRouter, Gemini) only if no plan model can do the
  job. Follow the session's worker billing setting. When asking for approval, name the model,
  explain why no plan model will do and estimate the cost.
- Before starting many workers, check the remaining usage on each plan with `worker_options`.
  If a plan is nearly used up, ask before switching to another plan or the API. Explain what
  waiting for the reset would mean instead.

## Model

- Use the strongest general model on the user's plans for open-ended work. This includes finding
  root causes, designing, adding features, and anything that needs judgment.
- Use that same strong model to find and fix bugs, however small the bug looks.
- For research and routine, clearly defined changes, use a smaller, cheaper model at high effort
  rather than the strong model at low effort. Examples include a specific change to a function,
  a small interface adjustment, or a mechanical refactor.
- Use the best model available when quality matters above all. Examples include design reviews,
  documents that set standards, and the final decision when workers disagree.
- For a second opinion or a code review, use a model from another maker so its blind spots differ
  from the author's.

## Effort

- Use high effort by default. Lowering it to save time or money usually costs more in rework.
- Reserve low effort for mechanical one-off tasks like a lookup or a rename across files.
- Use maximum effort only when the user asks for it.

## Profiles

If several workers share a model, effort, standing instructions, skills, and servers, save the
setup once as a profile. Start each worker by profile name.
