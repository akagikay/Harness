# Team thread: cache backend

- Priya: the managed p99 is 240 ms, I saw it in the old benchmark. That misses
  our 200 ms target, so managed is out.
- Sam: that benchmark is from 2024 in eu-west; the vendor's current SLA section
  says 180 ms in us-east. Use the vendor document, not the old note.
- Priya: fine. Then what about hybrid?
- Sam: hybrid is $2,400 per month for the split deployment, with p99 190 ms
  measured in the pilot. No incident history yet, so we plan zero incident cost.
- Priya: and self-hosted is $1,061 infrastructure plus the incident history.
- Sam: right. Remember ADR-004 amortises quarterly incidents over 3 months.
