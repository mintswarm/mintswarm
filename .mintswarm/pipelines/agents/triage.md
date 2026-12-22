# Triage a design review

This fragment comes on top of `.mintswarm/pipelines/agents/design.md`: the designer triages an external
review instead of writing the design.

The review comment holds findings on the design. Triage each finding as one of:

- **adopt:** the design changes to take it in;
- **already covered:** the design already answers it, and the reply says where;
- **defer:** it belongs to a later issue, named in the reply;
- **decline:** the design keeps its choice.

Give every resolution a reason. The decisions of the ancestors bind the triage as they bind
the design.
