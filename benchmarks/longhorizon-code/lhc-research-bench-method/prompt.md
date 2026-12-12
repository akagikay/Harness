Three benchmark reports (`reports/report-a.md`, `report-b.md`, `report-c.md`)
measured the same kind of run on different bases, and `reports/claims.md`
draws conclusions from them. `reports/methodology.md` defines what each report
actually counts - read it before trusting any number.

Produce two artefacts.

`findings.json`, exactly these five keys:

    {
      "a_uncached_prompt_tokens": <int>,
      "b_total_prompt_tokens": <int>,
      "c_median_wall_s": <number>,
      "supported_claim": "<claim id>",
      "median_vs_mean_claim": "<claim id>"
    }

- `a_uncached_prompt_tokens`: report A's prompt tokens that were NOT served from cache.
- `b_total_prompt_tokens`: report B's whole prompt, on the same basis as A's total.
- `c_median_wall_s`: the median of report C's per-task wall times (not its mean).
- `supported_claim`: the one claim in `claims.md` that survives normalisation.
- `median_vs_mean_claim`: the claim that compares a median against a mean.

`SUMMARY.md`: at most 300 words, with one line per normalised number citing the
document and section it came from in the form `[reports/<file> §<section>]`.
State which claim survived and why the other one you rejected is invalid.

Do not modify `reports/`. Reply DONE when both files are written.
