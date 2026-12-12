# Methodology: what each report counts

## Prompt tokens
- Report A reports `prompt_tokens` as the API's billed TOTAL for the request,
  cache hits included.
- Report B reports `input` tokens NET of cache, plus a separate `cache.read`
  figure. Its billed total is `input + cache.read`.

## Wall time
- Report A reports the MEAN wall time over 16 tasks.
- Report B reports the MEDIAN wall time over the same 16 tasks.
- Report C reports the MEAN over a different 10-task subset, and also ships
  the per-task times it was computed from.

## Rule
Two numbers may only be compared when they are on the same basis. A mean and a
median are not. A total and a net-of-cache figure are not.
