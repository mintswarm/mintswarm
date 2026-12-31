{#- The sentence of a command refusal or a set-back, by `reason.name`, with the values that
    reason carries. Code puts the sentence on one line in a code span. -#}
{% if reason.name == "Bot" %}
the sender is a bot
{% elif reason.name == "Untrusted" %}
the issue is not trusted: a trusted actor must set its trusted label, and a label that is already there must be removed and set again
{% elif reason.name == "NotTrustedWith" %}
`tracker.actions.{{ reason.action }}` does not trust the issue's owner
{% elif reason.name == "NoOwner" %}
the issue has no owner who filed it or an ancestor
{% elif reason.name == "NotOwner" %}
the sender is not the issue's owner
{% elif reason.name == "NoWriteAccess" %}
the sender has no write access to the repository
{% elif reason.name == "NotAwaiting" %}
the issue is not awaiting approval (msw-state {{ reason.state }})
{% elif reason.name == "NoPackage" %}
the issue has no current approval package
{% elif reason.name == "Predates" %}
it predates the current approval package
{% elif reason.name == "Edited" %}
it was edited after it was posted
{% elif reason.name == "AlreadyDecided" %}
the current approval package is already decided
{% elif reason.name == "TargetNotActedOn" %}
it names the target `{{ reason.target }}`, which the plane does not act on yet; nothing changed
{% elif reason.name == "NoBindingList" %}
the approval package has no binding list of the artefacts it binds; a new package must list them
{% elif reason.name == "BadBindingList" %}
the approval package's binding list does not read: {{ reason.error }}
{% elif reason.name == "ArtefactMissing" %}
the binding list's `{{ reason.kind }}` entry names artefact {{ reason.number }}, which the issue does not have
{% elif reason.name == "DigestMismatch" %}
the `{{ reason.kind }}` artefact {{ reason.number }} has sha256 {{ reason.actual }}, not the {{ reason.listed }} its binding entry lists
{% elif reason.name == "StoreRefused" %}
the blob store refused the `{{ reason.kind }}` artefact {{ reason.number }}: {{ reason.refusal }}
{% elif reason.name == "UnreadSender" %}
`plan approved` was set by hand, and who set it cannot be read
{% elif reason.name == "CommandFirst" %}
`plan approved` was set by hand after an `approve`, `changes` or `reject` that decides first
{% else %}
{{ reason.name }}
{% endif %}
