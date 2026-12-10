# Models

`omatik` talks to any OpenAI-compatible endpoint: in the cloud, or on the
same machine — Ollama, llama.cpp, LM Studio, vLLM. This page is for the
person who runs `omatik`: the three settings that point it at a model, the
two sets of names they are read from, and what each error means and what to
do about it.

## The three settings

| Setting | Where it comes from, first with a value wins | Default |
|---|---|---|
| `base_url` | `--base-url`, then `OMATIK_BASE_URL`, then `OPENAI_BASE_URL`, then `base-url` in `omatik.toml` | `http://localhost:11434/v1`, a local Ollama |
| `model` | `--model`, then `OMATIK_MODEL`, then `OPENAI_MODEL`, then `model` in `omatik.toml` | none. It must be set, or the run stops |
| `api_key` | the environment only: `OMATIK_API_KEY`, then `OPENAI_API_KEY` | none. A local server needs no key |

Each setting is resolved on its own: a flag for the model does not stop the
file from supplying the base url. A value that is there but empty counts as
no value, and the next place is read.

The proxy variables of the shell have no effect: `HTTP_PROXY`, `HTTPS_PROXY`,
`ALL_PROXY`, and their lower-case names are not read. The client is built
with no proxy, and omatik always talks to the base url directly.

The key is an exception: it has no flag and no place in `omatik.toml`,
because the agent can read that file. It comes from the environment alone,
and it is never printed — not in an error, not in an event. Put it in
`OMATIK_API_KEY` or `OPENAI_API_KEY`, and never in the base url. Two
refusals stand before anything is sent: a base url whose authority carries
a password in it — plainly written, or behind an escaped colon — or whose
user information holds percent escapes that cannot be read is refused,
with no part of it in the error — a failure to connect prints the address
the request went to, which is built on the base url — and a key never goes
over plain `http` to another machine: `localhost`, an address in
`127.x.x.x` with each number written without a leading zero
(`127.0.0.01` does not count), and `::1` are this machine.

## The two sets of names

Every setting is read first at its `OMATIK_` name, then at the `OPENAI_`
name of the same kind. The `OPENAI_` names are in wide use, and a CI job
often has one set already:

| Setting | Read first | Read second |
|---|---|---|
| `base_url` | `OMATIK_BASE_URL` | `OPENAI_BASE_URL` |
| `model` | `OMATIK_MODEL` | `OPENAI_MODEL` |
| `api_key` | `OMATIK_API_KEY` | `OPENAI_API_KEY` |

An `OMATIK_` name that is set always wins over its `OPENAI_` name.

## What each error means

| Error | What it means | What to do |
|---|---|---|
| `Config` | No model is set, the base url is not `http` or `https`, the base url carries a password in it, or user information whose percent escapes cannot be read, or a key would go over plain `http` to another machine (`localhost`, an address in `127.x.x.x` with each number written without a leading zero, and `::1` are this machine) | Set `--model`, `OMATIK_MODEL` or `model` in `omatik.toml`; keep the `http://` or `https://`; put the key in `OMATIK_API_KEY` or `OPENAI_API_KEY`, never in the base url; with a key set, use `https` or a server on this machine |
| `Connect` | Nothing answers at the address | Check that the server is running, and that the base url points at it — it usually ends in `/v1` |
| `Status` | The endpoint answered with an error status, and the message says which | 401: the key was refused, check `OMATIK_API_KEY` or `OPENAI_API_KEY`. 404: the address is likely wrong, the base url usually ends in `/v1`. 429 or 5xx: the endpoint is busy or failing; omatik retries these twice before giving up |
| `Decode` | The endpoint failed inside its stream of 200, or answered 200 with something that is not an event stream, or a line of the stream went over 8 MiB, or one turn went over 16 MiB of JSON | Retry the prompt; if it repeats, the endpoint may not speak streaming chat completions as expected |
| `Timeout` | A time limit was hit, and the message says which: 30 seconds to connect, 120 seconds without any byte, or a request that could not be sent — a write that made no progress for as long as the read limit. That last one is a limit on standing still, not on the whole body: a large conversation on a slow link is not cut | Check that the server is up and answering; a slow model may need a longer limit in a later version |
| `Io` | The connection broke | Retry; if it repeats, check the network between omatik and the endpoint |
| `Cancelled` | The run was cancelled. The cancel is answered at once wherever the turn waits, and no further attempt is made. A thread that sits in one read may stay until the read's own limit ends it | Nothing to do |
