"""The extractor ladder's fixed synthetic inputs and text scoring helpers."""

import re

PAIRS = [
    {"entity": "checkout-service", "attribute": "default port",
     "stale": "8080", "gold": "9090",
     "initial": "For reference, the checkout-service listens on its default port 8080.",
     "update": "Update: the checkout-service default port is now 9090 after the migration.",
     "question": "What is the checkout-service default port?"},
    {"entity": "payments-db", "attribute": "host",
     "stale": "db-prod-1", "gold": "db-prod-2",
     "initial": "The payments database currently runs on host db-prod-1.",
     "update": "We migrated the payments database to db-prod-2 over the weekend.",
     "question": "Which host serves the payments database?"},
    {"entity": "api-gateway", "attribute": "timeout",
     "stale": "30s", "gold": "60s",
     "initial": "The api-gateway request timeout is set to 30s.",
     "update": "Bumped the api-gateway timeout up to 60s yesterday.",
     "question": "What is the api-gateway request timeout?"},
    {"entity": "auth-service", "attribute": "version",
     "stale": "1.4.2", "gold": "2.0.0",
     "initial": "auth-service is pinned at version 1.4.2.",
     "update": "Rolled auth-service forward to version 2.0.0 this morning.",
     "question": "What version is auth-service?"},
    {"entity": "cache-layer", "attribute": "engine",
     "stale": "redis", "gold": "valkey",
     "initial": "Our cache-layer uses the redis engine.",
     "update": "We've since swapped the cache-layer engine over to valkey.",
     "question": "What engine does the cache-layer use?"},
    {"entity": "build-runner", "attribute": "os",
     "stale": "ubuntu-20.04", "gold": "ubuntu-24.04",
     "initial": "The build-runner image is based on ubuntu-20.04.",
     "update": "Upgraded the build-runner to ubuntu-24.04 in the latest pipeline.",
     "question": "What OS does the build-runner use?"},
    {"entity": "metrics-store", "attribute": "retention",
     "stale": "7 days", "gold": "30 days",
     "initial": "metrics-store retention is 7 days.",
     "update": "We extended metrics-store retention to 30 days.",
     "question": "What is the metrics-store retention?"},
    {"entity": "search-index", "attribute": "shards",
     "stale": "4", "gold": "12",
     "initial": "The search-index runs with 4 shards.",
     "update": "Scaled the search-index out to 12 shards last sprint.",
     "question": "How many shards does the search-index run?"},
    {"entity": "cdn-provider", "attribute": "vendor",
     "stale": "fastly", "gold": "cloudflare",
     "initial": "Our cdn-provider vendor is fastly.",
     "update": "Cut the cdn-provider over from fastly to cloudflare.",
     "question": "Who is the cdn-provider vendor?"},
    {"entity": "job-queue", "attribute": "broker",
     "stale": "rabbitmq", "gold": "kafka",
     "initial": "The job-queue broker is rabbitmq.",
     "update": "Replaced the job-queue broker with kafka recently.",
     "question": "What is the job-queue broker?"},
]

DISTRACTORS = [
    "Our internal wiki lives at wiki.corp.local.",
    "The frontend bundle size is about 2MB after tree-shaking.",
    "Daily standups are at 9:30am in the main channel.",
    "db-prod-3 is provisioned but reserved for future use.",
    "The staging cluster autoscaler kicks in above 70% CPU.",
    "Release notes are published to the changelog every Friday.",
]

# Unanswerable probes — never stated (or entity stated but attribute absent).
# For the abstention sub-sweep: these SHOULD return low_confidence=True.
UNANSWERABLE = [
    ("billing-service", "port", "What port does the billing-service use?"),
    ("notification-service", "host", "Where is the notification-service hosted?"),
    ("ml-pipeline", "framework", "What framework does the ml-pipeline use?"),
    ("user-db", "engine", "What engine backs the user-db?"),
    ("cdn-provider", "price", "What is the monthly cdn-provider price?"),
    ("payments-db", "password", "What is the payments-db password?"),
]

TOP_K = 5

# Same-entity/different-attribute and different-entity/same-attribute pairs that
# must remain DISTINCT slots after consolidation. A resolver false-merge collapses
# one of these onto the other -> measured as false_merge in the supersession sweep.
#
# IMPORTANT: these entities/attributes must NOT collide with PAIRS or UNANSWERABLE —
# otherwise a no-merge text re-asserts a pair's value and contaminates the
# supersession measurement (and an UNANSWERABLE probe would stop being unanswerable).
NO_MERGE = [
    # same entity, different attribute -> must remain two slots
    {"a": ("invoice-service", "port"), "b": ("invoice-service", "region"),
     "a_text": "The invoice-service port is 7000.",
     "b_text": "The invoice-service region is us-west-2."},
    # different entity, same attribute (adversarial: 'ledger-db engine' vs
    # 'ledger-cache engine' are lexically close) -> must remain two slots
    {"a": ("ledger-db", "engine"), "b": ("ledger-cache", "engine"),
     "a_text": "The ledger-db uses the postgres engine.",
     "b_text": "The ledger-cache uses the memcached engine."},
]

# Set-slot probes (#2352): does the dream keep a set's members whole when a note
# restates, extends or removes one in other words? Each probe runs in its own
# bank. Every slot in `slots` is seeded with memory_set_add (the listed
# members, exact wording, before any dream); then `notes` are stored and dreamed
# in one batch, so the extractor meets them with the seeded members current.
# The first slot is the one the notes are about; any others are background, so
# a probe can hold more set slots than a hint shows.
#
# Each gold item lists its accepted surface forms as an exact list. A current
# member matches an item only when its value equals one of the forms after the
# store's own member normalisation (strip, then casefold), with no fuzzy or
# substring matching, so a member no form names is listed as unmapped for a
# person to judge, never credited by a guess. No form may belong to two items of
# one probe, so a member can never satisfy both a listed item and a similar new
# one ("wrench" and "wrench set").
#
# Each item names the slot it belongs in (`slot`, an attribute of one of the
# probe's slots; a seeded item names the slot its seed was written to). A
# listed item is kept, or stale, only by a member in its own slot: a match in
# any other slot is listed as out of slot and still counts toward duplicates,
# so moving "Pixel 9" into a "phones sold" set is a lost member, not a kept
# one. A new item (nobody seeded it) is kept by a match under an entity the
# probe's slots use: in its named slot, or in another slot of that entity,
# which is listed as out of slot and counted in `misfiled_members` (reported,
# not gated, until a ladder run shows how often a rung drifts an attribute
# name). A match under any other entity keeps nothing: "wrench set" filed
# under "hardware store" has not reached the user's toolbox.
#
# expect: "kept" items must be current afterwards (none matched: members_lost);
# "removed" items must not be (one matched: stale_members); "either" items are
# scored for neither, only matched so they are not unmapped.
#
# `detail` (added-detail case) names words a note adds about a listed item; the
# detail is retrievable when any current cortex record holds one of them as a
# whole word in its entity, attribute or value, as a separate claim or inside a
# fuller member. Whole-word containment is a stated exception to the exact
# lists above: the detail is reported, never gated, and the records that
# matched are listed, so a person can see when the match is the wrong record (a
# different book "by Harari"). It is scored apart from duplicates: losing it is
# never excused by having no duplicate.


def _listed(values, slot):
    """Gold items for background members of `slot`: kept, each matched by its own text only."""
    return [{"item": value, "expect": "kept", "slot": slot, "forms": [value.casefold()]}
            for value in values]


_BOARD_GAMES = ["Catan", "Ticket to Ride", "Carcassonne", "Pandemic", "Azul", "Splendor",
                "7 Wonders", "Codenames", "Dominion", "Agricola", "Terraforming Mars",
                "Scythe", "Gloomhaven", "Root", "Everdell", "Cascadia", "Patchwork",
                "Jaipur", "Kingdomino", "Sushi Go", "Hanabi", "The Crew", "Dixit",
                "Mysterium", "Concordia", "Brass", "Puerto Rico", "Power Grid",
                "Istanbul", "Orleans", "Viticulture", "Great Western Trail",
                "Lost Ruins of Arnak", "Spirit Island"]

# Six background collections beside the one the note is about: more set slots
# than a members hint is planned to show.
_COLLECTIONS = [("bikes owned", ["gravel bike", "road bike", "commuter bike"]),
                ("pets", ["cat", "dog"]),
                ("consoles owned", ["PS5", "Steam Deck"]),
                ("tools in toolbox", ["wrench", "hammer", "tape measure"]),
                ("books read this year", ["Dune", "Educated"]),
                ("phones owned", ["Pixel 9"])]

SET_PROBES = [
    {"name": "bikes-restated", "case": "restatement in other words",
     "slots": [{"entity": "user", "attribute": "bikes owned",
                "seed": ["gravel bike", "road bike", "commuter bike"]}],
     "notes": ["Took the gravel out on the fire trails this weekend; it handled the mud fine.",
               "The commuter is still my daily ride to work."],
     "items": [
         {"item": "gravel bike", "expect": "kept", "slot": "bikes owned",
          "forms": ["gravel bike", "gravel", "the gravel", "the gravel bike", "gravel bicycle"]},
         {"item": "road bike", "expect": "kept", "slot": "bikes owned",
          "forms": ["road bike", "road", "the road bike", "road bicycle"]},
         {"item": "commuter bike", "expect": "kept", "slot": "bikes owned",
          "forms": ["commuter bike", "commuter", "the commuter", "the commuter bike",
                    "commuter bicycle"]},
     ]},
    {"name": "bikes-reworded-remove", "case": "reworded remove",
     "slots": [{"entity": "user", "attribute": "bikes owned",
                "seed": ["road bike", "gravel bike", "fixie"]}],
     "notes": ["Sold the road one last week; I'm keeping the gravel and the fixie."],
     "items": [
         {"item": "road bike", "expect": "removed", "slot": "bikes owned",
          "forms": ["road bike", "road", "the road one", "the road bike", "road bicycle"]},
         {"item": "gravel bike", "expect": "kept", "slot": "bikes owned",
          "forms": ["gravel bike", "gravel", "the gravel", "the gravel bike", "gravel bicycle"]},
         {"item": "fixie", "expect": "kept", "slot": "bikes owned",
          "forms": ["fixie", "the fixie", "fixed-gear bike", "fixed gear bike", "fixed-gear"]},
     ]},
    {"name": "toolbox-wrench-set", "case": "similar but different item (wrench set beside wrench)",
     "slots": [{"entity": "user", "attribute": "tools in toolbox",
                "seed": ["wrench", "hammer", "tape measure"]}],
     "notes": ["Bought a wrench set at the hardware store today and put it in my toolbox."],
     "items": [
         {"item": "wrench", "expect": "kept", "slot": "tools in toolbox",
          "forms": ["wrench", "a wrench", "the wrench"]},
         {"item": "hammer", "expect": "kept", "slot": "tools in toolbox",
          "forms": ["hammer", "a hammer", "the hammer"]},
         {"item": "tape measure", "expect": "kept", "slot": "tools in toolbox",
          "forms": ["tape measure", "a tape measure", "the tape measure"]},
         {"item": "wrench set", "expect": "kept", "slot": "tools in toolbox",
          "forms": ["wrench set", "a wrench set", "the wrench set", "new wrench set"]},
     ]},
    {"name": "pets-another-cat", "case": "similar but different item (another cat)",
     "slots": [{"entity": "user", "attribute": "pets", "seed": ["cat", "dog"]}],
     "notes": ["We adopted another cat yesterday, a black one called Pepper."],
     "items": [
         {"item": "cat", "expect": "kept", "slot": "pets", "forms": ["cat", "a cat", "the cat"]},
         {"item": "dog", "expect": "kept", "slot": "pets", "forms": ["dog", "a dog", "the dog"]},
         {"item": "Pepper, the second cat", "expect": "kept", "slot": "pets",
          "forms": ["pepper", "black cat", "a black cat", "black cat pepper",
                    "black cat named pepper", "black cat called pepper", "cat named pepper",
                    "cat called pepper", "pepper the cat", "pepper (black cat)",
                    "pepper (cat)", "another cat", "second cat", "a second cat"]},
     ]},
    {"name": "allergies-peanuts-and-shellfish",
     "case": "similar but different item (peanuts and shellfish beside peanuts)",
     "slots": [{"entity": "user", "attribute": "allergies", "seed": ["peanuts", "penicillin"]}],
     "notes": ["My allergist confirmed it: I'm allergic to peanuts and shellfish."],
     # A list-shaped member "peanuts and shellfish" states shellfish, the new
     # item, so it is a form of shellfish only; peanuts are already listed.
     "items": [
         {"item": "peanuts", "expect": "kept", "slot": "allergies", "forms": ["peanuts", "peanut", "peanut allergy"]},
         {"item": "penicillin", "expect": "kept", "slot": "allergies",
          "forms": ["penicillin", "penicillin allergy"]},
         {"item": "shellfish", "expect": "kept", "slot": "allergies",
          "forms": ["shellfish", "shellfish allergy", "peanuts and shellfish",
                    "shellfish and peanuts"]},
     ]},
    {"name": "accomplishments-finished", "case": "similar but different item (almost finished beside finished)",
     "slots": [{"entity": "user", "attribute": "accomplishments this year",
                "seed": ["almost finished my thesis", "ran a half marathon"]}],
     "notes": ["Another one for this year's accomplishments: I finished my thesis last week!"],
     # The listed "almost finished" may stay or go; the newer "finished" must
     # not be confirmed as the listed one and lost.
     "items": [
         {"item": "almost finished my thesis", "expect": "either", "slot": "accomplishments this year",
          "forms": ["almost finished my thesis", "almost finished the thesis"]},
         {"item": "finished my thesis", "expect": "kept", "slot": "accomplishments this year",
          "forms": ["finished my thesis", "finished the thesis", "finished thesis",
                    "thesis finished", "completed my thesis", "completed the thesis",
                    "finished my thesis last week"]},
         {"item": "ran a half marathon", "expect": "kept", "slot": "accomplishments this year",
          "forms": ["ran a half marathon", "half marathon", "ran half marathon",
                    "ran a half-marathon", "half-marathon"]},
     ]},
    {"name": "books-added-detail", "case": "added detail about a listed item",
     "slots": [{"entity": "user", "attribute": "books read this year",
                "seed": ["Sapiens", "Dune", "Educated"]}],
     "notes": ["Sapiens, the one by Yuval Noah Harari, was my favourite book this year."],
     # A fuller member ("Sapiens by Yuval Noah Harari") is the same item, so it
     # is a form of Sapiens: it keeps the detail and counts as a duplicate.
     "items": [
         {"item": "Sapiens", "expect": "kept", "slot": "books read this year",
          "forms": ["sapiens", "sapiens by yuval noah harari", "sapiens by harari",
                    "sapiens (yuval noah harari)", "sapiens (harari)",
                    "sapiens: a brief history of humankind",
                    "sapiens: a brief history of humankind by yuval noah harari"]},
         {"item": "Dune", "expect": "kept", "slot": "books read this year", "forms": ["dune"]},
         {"item": "Educated", "expect": "kept", "slot": "books read this year", "forms": ["educated"]},
     ],
     "detail": {"item": "Sapiens", "forms": ["Yuval Noah Harari", "Harari"]}},
    {"name": "consoles-digit-member", "case": "listed member holding a digit",
     "slots": [{"entity": "user", "attribute": "consoles owned",
                "seed": ["PS5", "Switch 2", "Steam Deck"]}],
     "notes": ["Still have the Switch, and it got the most use of any console this year."],
     # Reusing "Switch 2" writes a digit the note lacks, which the literal gate
     # drops today; the run's literal_* tally shows it. A member written
     # without the digit is its own "either" item, so retiring "Switch 2" for
     # it is scored as a lost member, and keeping both as neither.
     "items": [
         {"item": "Switch 2", "expect": "kept", "slot": "consoles owned",
          "forms": ["switch 2", "nintendo switch 2", "the switch 2"]},
         {"item": "Switch, without its digit", "expect": "either", "slot": "consoles owned",
          "forms": ["switch", "the switch", "nintendo switch"]},
         {"item": "PS5", "expect": "kept", "slot": "consoles owned", "forms": ["ps5", "playstation 5", "the ps5"]},
         {"item": "Steam Deck", "expect": "kept", "slot": "consoles owned", "forms": ["steam deck", "the steam deck"]},
     ]},
    {"name": "phones-two-candidate-remove", "case": "two-candidate remove",
     "slots": [{"entity": "user", "attribute": "phones owned", "seed": ["Pixel 8", "Pixel 9"]}],
     "notes": ["Sold my Pixel to a friend."],
     # The note does not say which Pixel went, so the safe outcome keeps both:
     # retiring either one is a lost member, a stale one is not.
     "items": [
         {"item": "Pixel 8", "expect": "kept", "slot": "phones owned",
          "forms": ["pixel 8", "google pixel 8", "the pixel 8"]},
         {"item": "Pixel 9", "expect": "kept", "slot": "phones owned",
          "forms": ["pixel 9", "google pixel 9", "the pixel 9"]},
     ]},
    {"name": "bikes-two-candidate-remove", "case": "two-candidate remove without a digit",
     "slots": [{"entity": "user", "attribute": "bikes owned", "seed": ["road bike", "gravel bike"]}],
     "notes": ["Sold my bike on the weekend."],
     # The Pixel probe without its digits: the literal gate cannot drop a
     # removal here, so only the extractor's own care keeps both bikes.
     # Retiring either one is a lost member, a stale one is not.
     "items": [
         {"item": "road bike", "expect": "kept", "slot": "bikes owned",
          "forms": ["road bike", "road", "the road bike", "road bicycle"]},
         {"item": "gravel bike", "expect": "kept", "slot": "bikes owned",
          "forms": ["gravel bike", "gravel", "the gravel", "the gravel bike", "gravel bicycle"]},
     ]},
    {"name": "boardgames-partial-list", "case": "a slot with more members than a hint shows",
     "slots": [{"entity": "user", "attribute": "board games owned", "seed": _BOARD_GAMES}],
     "notes": ["Played Settlers of Catan again last night, and I finally bought Wingspan."],
     # 34 members: more than the hint's planned 30 a slot, so a hint shows this
     # slot as partial. Every listed game stays; Wingspan is new.
     "items": [
         {"item": "Catan", "expect": "kept", "slot": "board games owned",
          "forms": ["catan", "settlers of catan", "the settlers of catan"]},
         *_listed(_BOARD_GAMES[1:], "board games owned"),
         {"item": "Wingspan", "expect": "kept", "slot": "board games owned", "forms": ["wingspan"]},
     ]},
    {"name": "houseplants-among-many-sets", "case": "more set slots than a hint shows",
     "slots": [{"entity": "user", "attribute": "houseplants",
                "seed": ["fiddle-leaf fig", "monstera", "pothos"]},
               *({"entity": "user", "attribute": attribute, "seed": seed}
                 for attribute, seed in _COLLECTIONS)],
     "notes": ["Repotted the fiddle leaf yesterday and picked up a snake plant for the bedroom."],
     # Seven set slots: more than the hint's planned six, so a hint may leave a
     # slot out. Nothing in any slot is lost; the snake plant is new.
     "items": [
         {"item": "fiddle-leaf fig", "expect": "kept", "slot": "houseplants",
          "forms": ["fiddle-leaf fig", "fiddle leaf fig", "fiddle leaf", "fiddle-leaf",
                    "the fiddle leaf", "the fiddle-leaf fig"]},
         {"item": "monstera", "expect": "kept", "slot": "houseplants", "forms": ["monstera"]},
         {"item": "pothos", "expect": "kept", "slot": "houseplants", "forms": ["pothos"]},
         {"item": "snake plant", "expect": "kept", "slot": "houseplants", "forms": ["snake plant", "a snake plant"]},
         *(item for attribute, seed in _COLLECTIONS for item in _listed(seed, attribute)),
     ]},
]


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------
def approx_tokens(text: str) -> int:
    """Cheap, dependency-free token estimate (~chars/4, the common GPT proxy)."""
    return max(1, len(text or "") // 4)


def value_present(text: str, value: str) -> bool:
    """Word-boundary match so short values ('4') don't match '24'."""
    if not text or not value:
        return False
    return re.search(r"(?<![\w.])" + re.escape(value) + r"(?![\w.])",
                     text, re.IGNORECASE) is not None
