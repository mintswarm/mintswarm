{#- The sentence a merge refusal lists for one reason, by `reason.name`, with `reason.missing`,
    the names of the missing required CI checks. Code puts the sentence on one line in a code
    span. -#}
{% if reason.name == "NoLinkedIssue" %}
the branch links no issue
{% elif reason.name == "IssueUntrusted" %}
the linked issue is not trusted: a trusted actor must set its trusted label, and a label that is already there must be removed and set again
{% elif reason.name == "IssueNotAwaitingMerge" %}
the linked issue is not awaiting merge
{% elif reason.name == "NotOpen" %}
the pull request is not open
{% elif reason.name == "Draft" %}
the pull request is a draft
{% elif reason.name == "WrongBase" %}
the pull request targets another base
{% elif reason.name == "NotFactoryBranch" %}
the head branch is not a factory branch
{% elif reason.name == "ForkHead" %}
the head branch is not in this repository
{% elif reason.name == "Hold" %}
the pull request carries the hold label
{% elif reason.name == "MergeabilityUnknown" %}
GitHub has not worked out whether the pull request is mergeable
{% elif reason.name == "NotMergeable" %}
GitHub reports the pull request not mergeable
{% elif reason.name == "Conflict" %}
the pull request conflicts with its base
{% elif reason.name == "ChecksNotAtHead" %}
the checks were read at another commit than the head
{% elif reason.name == "NoRequiredCiCheck" %}
a required CI check is missing{% if reason.missing %}: {{ reason.missing | join(", ") }}{% endif %}
{% elif reason.name == "RequiredCiSuiteMissing" %}
a required CI check's suite is missing
{% elif reason.name == "ForeignRequiredCiRun" %}
a run in a required CI check's suite is by another App
{% elif reason.name == "SuiteNotSucceeded" %}
a check suite has not succeeded
{% elif reason.name == "RunNotSucceeded" %}
a check run has not succeeded
{% elif reason.name == "NoGlossaryCheck" %}
the glossary check has not succeeded
{% elif reason.name == "TooManyStatuses" %}
there are more statuses than one page shows
{% elif reason.name == "StatusNotSucceeded" %}
a commit status has not succeeded
{% elif reason.name == "UnresolvedThreads" %}
a review thread is unresolved
{% elif reason.name == "ReviewRerequested" %}
a review was requested again
{% elif reason.name == "ApprovalsNotTrusted" %}
no approval is trusted
{% elif reason.name == "NotCovered" %}
the approvals do not cover every approval group
{% elif reason.name == "ShapeChanged" %}
an approval was not shown to keep the approved shape
{% elif reason.name == "HeadNotApproved" %}
the head moved since it was checked
{% elif reason.name == "ForeignIssue" %}
the head branch names another issue
{% elif reason.name == "NoApprovalSteer" %}
no approval steer names the head
{% elif reason.name == "ApprovalWithdrawn" %}
a later steer withdraws the approval
{% elif reason.name == "NotOpenedByBee" %}
the glossary pull request was not opened by the bee
{% elif reason.name == "NoChangedFiles" %}
the glossary pull request changes no file
{% elif reason.name == "NonGlossaryFile" %}
the glossary pull request changes a file outside the glossary
{% elif reason.name == "NoGlossaryMarker" %}
the glossary pull request's body has no glossary marker
{% elif reason.name == "SourceNotSingle" %}
the glossary pull request does not cite exactly one source comment
{% elif reason.name == "SourceUnreadable" %}
the glossary pull request's source comment cannot be read
{% elif reason.name == "SourceNotRecord" %}
the glossary pull request's source is not an approval record
{% elif reason.name == "SourceByBot" %}
the glossary pull request's source was written by another bot
{% elif reason.name == "SourceNotPermitted" %}
the glossary pull request's source author may not approve it
{% elif reason.name == "SourceNotBefore" %}
the glossary pull request's source was not written before it
{% elif reason.name == "SteerOnGlossaryPr" %}
a steer is on the glossary pull request
{% elif reason.name == "SteerOnJudgedPr" %}
a steer is on the pull request
{% elif reason.name == "RecordTool" %}
the landing decision record does not read as one
{% elif reason.name == "RecordHead" %}
the landing decision record judged another pull request or head
{% elif reason.name == "FloorFailed" %}
the landing floor is not usable
{% elif reason.name == "FloorHit" %}
a landing floor rule hit
{% elif reason.name == "HardTrigger" %}
the landing judgement holds a hard trigger
{% elif reason.name == "LowConfidence" %}
the landing judgement's confidence is too low
{% elif reason.name == "NoChanges" %}
the pull request changes no file
{% elif reason.name == "SafetyVerdict" %}
the judgement gives no safe verdict on a protected path or a waived hard trigger
{% elif reason.name == "ChangedDuringChecks" %}
the pull request changed during the checks
{% elif reason.name == "LandingCheckNotPosted" %}
the keeper could not set mintswarm/landing to success
{% else %}
{{ reason.name }}
{% endif %}
