# OpenRouter

Use `openrouter:<slug>` for any model OpenRouter serves, for example
`openrouter:moonshotai/kimi-k3`. The OpenRouter group in `/model` lists the models you've chosen
along with their context sizes and prices.

Open the last row in the group to see all models that support tool calls. Agents need this
support. Type to filter by name or slug and press Enter to choose a model. For slug completion
from the same list, type `/model openrouter:` followed by a few letters.

Arko fetches the list without an API key and caches it in memory for ten minutes before fetching
it again. The fetch never delays a model request.

## Settings

`/openrouter` opens a menu in the full-screen view and shows the current settings elsewhere. Use
these commands to change them:

| Command | Setting |
|---|---|
| `/openrouter zdr on\|off` | With zero data retention on, only providers that retain no data can serve requests. Fewer models offer it and only those appear in the list. |
| `/openrouter data-collection allow\|deny` | `deny` excludes providers that collect your prompts. Zero data retention already excludes them. |
| `/openrouter region any\|us\|eu\|us-or-eu` | Restricts requests to a region. `us-or-eu` uses the US if the model is available there and the EU otherwise. |
| `/openrouter sort default\|price\|throughput\|latency` | How OpenRouter orders the providers. |
| `/openrouter precision any\|fp8\|bf16` | The least precise weights a provider may serve. |
| `/openrouter only SLUGS\|none` | The only providers that may serve a request, such as `anthropic, google-vertex`. |
| `/openrouter ignore SLUGS\|none` | Providers that never serve a request. |
| `/openrouter refresh` | Fetches the list of models again. |

Regional routing requires an OpenRouter Business or Enterprise plan and limits the choice of
models. Your OpenRouter account's privacy settings still apply. Arko's settings can only make
them stricter.

In the terminal and in apps, changes take effect on each open session's next request. Other Arko
processes read the settings when they start their next session. Arko can't start a session on an
OpenRouter model if it can't read the file. Changing settings requires a file system that
supports file locks.

## The file

Arko saves these settings in `openrouter.json` in its own folder.

```json
{
  "region": "us-or-eu",
  "provider": {
    "zdr": true,
    "sort": "throughput",
    "only": ["anthropic", "google-vertex"],
    "max_price": { "prompt": 3 }
  },
  "recent": [
    { "slug": "moonshotai/kimi-k3", "label": "Kimi K3", "context": 262144, "input_price": 0.6, "output_price": 2.5 },
    "z-ai/glm-5"
  ]
}
```

`provider` is OpenRouter's [provider routing object](https://openrouter.ai/docs/guides/routing/provider-selection).
The menu and commands change `zdr`, `data_collection`, `sort`, `quantizations`, `only`, and
`ignore`. Arko also uses and preserves fields you add by hand, including `max_price` and
`allow_fallbacks`.

`recent` lists up to eight models, newest first. Each entry includes the details OpenRouter
reported when you chose the model. An entry can also be just the slug.
