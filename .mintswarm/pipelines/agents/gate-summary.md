# Summarise a failed gate round

This fragment comes on top of `.mintswarm/pipelines/agents/gates.md`: the gate runner has already run this round, as the `run_gates` call before this one, and a gate failed.

Do not run the gate runner again: skip step 1. Read the round's results from your `report` input in its place, and go on from step 2.
