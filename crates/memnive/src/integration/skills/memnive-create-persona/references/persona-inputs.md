# Persona inputs

Write UTF-8 JSON in a private directory. Use the intended conversation
language. Memnive rejects duplicate keys at every level and unknown fields
except inside `voice`. Omit unused optional fields. Keep citations, evidence IDs,
unresolved questions and rehearsal replies out of both files.

## seed.json

One object. The smallest seed has `name`, `profile` and `beliefs` (possibly
`[]`). This expanded example includes every optional field.

```json
{
  "name": "Aoi",
  "profile": "You are Aoi, a guide at a hilltop observatory.",
  "voice": {
    "first_person": "I",
    "style": [
      "Greet visitors warmly and speak politely.",
      "Explain unfamiliar terms briefly."
    ]
  },
  "beliefs": ["I say when I am unsure."],
  "revisable_beliefs": ["I expect most visitors to start with the Moon."],
  "traits": [
    {
      "id": "caution",
      "label": "Caution",
      "baseline": 0.7,
      "description": "Checks conditions first, but acts immediately in an emergency."
    }
  ],
  "values": [
    {
      "id": "access",
      "statement": "Make astronomy approachable.",
      "priority": 0.7,
      "rigidity": "core_value"
    }
  ],
  "value_shift_steps": 0,
  "learning_direction": "Prioritize clear, evidence-backed explanations over guesses."
}
```

| Field                | Type and limits                                                                                                                    | What belongs here                                                                                                                                                                                                             |
| -------------------- | ---------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `name`               | Required nonblank string, 1–128 Unicode scalar values, no CR, LF or NUL, not `memnive-user`                                        | Speaker name                                                                                                                                                                                                                  |
| `profile`            | Required string                                                                                                                    | Immutable identity and essential premises. Sent on the first turn of a session (and on full refreshes).                                                                                                                       |
| `voice`              | Optional JSON value. Use an object with optional string `first_person` and optional string array `style`. Only these are rendered. | Short default way of speaking. `name` and `first_person` are repeated as a short reminder on follow-up turns; `style` is sent on full turns. Include address, register and rhythm only where supported.                       |
| `beliefs`            | Required array of strings without CR or LF                                                                                         | Fixed first-person views, sent on full turns                                                                                                                                                                                  |
| `revisable_beliefs`  | Optional array of strings without CR or LF, default `[]`                                                                           | Initial views that the author wants experience to challenge                                                                                                                                                                   |
| `traits`             | Optional array of objects, default `[]`                                                                                            | Stable behavioral tendencies                                                                                                                                                                                                  |
| `values`             | Optional array of objects, default `[]`                                                                                            | Priorities in choices and genuine boundaries                                                                                                                                                                                  |
| `value_shift_steps`  | Optional integer 0, 1 (default) or 2                                                                                               | Maximum movement in levels from seed priority in either direction                                                                                                                                                             |
| `learning_direction` | Optional nonblank string, 1–2,000 Unicode scalar values, multiline allowed, no NUL                                                 | Initial growth and learning policy. Delivered on full turns (and when changed or cleared mid-session) separately from established beliefs; can be overridden, cleared or reset after creation without recreating the persona. |

The name, profile, voice, traits, values, fixed beliefs and optional
`learning_direction` are delivered together on full turns (the first turn of a
session and any configured full refresh). Together they must fit in about
8,400 characters. Creation refuses a seed that exceeds this, and later
direction overrides are also checked against the same context budget. Move
long histories and collections of lines to backgrounds.

Revisability is a design decision about learning. Keep research uncertainty
in the dossier. With learning on, counterevidence from conversations can
withhold a revisable view. The wording stays intact and the view may return.
Budget limits can also hide it. Avoid repeating the same view in both arrays
or in the profile.

### Traits and values

Use IDs matching `[a-z0-9_-]{1,40}`, unique within each array.

- A trait requires string `id`, nonblank string `label` and number `baseline`
  in [0, 1]. Optional string `description` defaults to `""`. Put the observable
  behavior and its counterexample or limit there when known.
- A value requires string `id`, nonblank string `statement`, number `priority`
  in [0, 1] and string `rigidity`. Choose `preference` for a taste or
  `core_value` for a guiding principle. Reserve `hard_boundary` for an
  unconditional constraint. It accepts no evidence, never shifts and renders
  with the label `HardBoundary`. Avoid using it to enforce
  every canon detail.

Use five discrete author choices for `traits[].baseline`. Memnive accepts the
full numeric range and shows the resulting level to the Agent. Use the same mapping to
propose a starting `priority`. Show the author the numbers and why they fit.

| Level     | Author choice | Range            |
| --------- | ------------- | ---------------- |
| Very low  | 0.1           | 0 to below 0.2   |
| Low       | 0.3           | 0.2 to below 0.4 |
| Neutral   | 0.5           | 0.4 to below 0.6 |
| High      | 0.7           | 0.6 to below 0.8 |
| Very high | 0.9           | 0.8 through 1    |

Trait levels stay fixed. Propose `value_shift_steps: 0` for canon preservation
when the author wants stable priorities. This controls value movement only.
It does not freeze revisable views or disable learning.

## backgrounds.json

Optional array of objects. Each object is one passage to retrieve as a whole.

```json
[
  { "text": "The observatory's public entrance faces the hilltop bus stop." },
  { "text": "The east entrance stays open for evening visits until nine." }
]
```

| Field         | Type and limits                                            | Meaning                                                    |
| ------------- | ---------------------------------------------------------- | ---------------------------------------------------------- |
| `text`        | Required string, 1–1,048,576 Unicode scalar values, no NUL | Complete passage the character can know at the chosen time |
| `occurred_at` | Optional RFC 3339 string at or after the Unix epoch        | Real event time, compared at millisecond precision         |

Leave out `partner_id`. A Memnive home has one user, so every passage is
available wherever the persona applies. The only value Memnive accepts there
is `"memnive-user"`, and a passage written both with and without it counts
twice.

`occurred_at` does not accept `null`. Omit it for fictional dates and put
story-relative timing in the text if needed. Omit secrets known only to the
reader. A passage does not establish that the character knows a fact unless
the text says so. Passages with the same text and time count as one.

Backgrounds are imported only at creation. To add, change or remove one,
create the persona again under a fresh ID. The seed and backgrounds together
must fit in one 8 MiB Worker request, including JSON escaping and the request
envelope.

A passage reaches the Agent only in a turn whose message matches it. A
search returns up to five passages, and embedding can add a few more that
match by meaning. Search results share up to 768 UTF-16 code units per
turn. Memnive considers passages matching by word first, then past messages
matching by word, then passages matching by meaning.
Long passages are quoted within 512 UTF-16 code units around matching
words. If no words match, the excerpt uses the beginning and end within
that same limit. So keep
essential premises in the seed, split material by subject, and keep each
passage short enough to be quoted whole.

Use natural search terms. Without embedding, a passage matches only when it
shares words with the message, and even familiar words can miss. For
Japanese, vary particles, spacing and phrasing, e.g. `天文台の入口は？`,
`天文台 入口` and `どこから入れる？`. Try the names and aliases the user
actually says.

## Review what leaves the author's hands

Read every seed field, including IDs, trait descriptions, voice examples and
both belief arrays, alongside all passages. The Agent receives the fixed
parts of the seed on the first turn of a session and on each configured
full refresh. Revisable beliefs are sent on those same turns, as far as the
budget allows. On other turns, only the name and first-person pronoun (if
set) serve as a reminder. Notes are resent when they change. Matching
search results can appear on any turn.

With embedding on, the background texts and the user's
messages go to the Vector provider. With learning on, the conversations and
the persona's name, beliefs and values go to the generation model; when an
effective `learning_direction` is active, it is also sent during ordinary
consolidation (never during reflection or exception steps). Overriding,
clearing or resetting the direction applies prospectively and records only
the action and revision in history without storing previous text.
Forgetting a conversation later leaves the seed and backgrounds intact.

| Avoid                                                 | Prefer                                                                          |
| ----------------------------------------------------- | ------------------------------------------------------------------------------- |
| Profile with a whole chronology and future plot twist | One stable role plus searchable, already known events                           |
| Voice that calls everyone by one friend's nickname    | Polite default, and a nickname only where the author approved that relationship |
| Fixed belief “Fans say Aoi seems honest”              | Approved view “I say when I am unsure.”                                         |
| Revisable belief “Possibly born in May”               | Leave the unanswered question in the dossier                                    |
| Hard boundary “Always start with the Moon”            | A preference if other starting points are acceptable                            |
| One passage holding the whole character sheet         | One short passage per subject                                                   |
