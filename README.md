# AskNavidrome

[![Documentation Generator](https://github.com/rosskouk/asknavidrome/actions/workflows/build_sphinx_docs.yml/badge.svg?branch=main)](https://github.com/rosskouk/asknavidrome/actions/workflows/build_sphinx_docs.yml) [![Docker Container](https://github.com/rosskouk/asknavidrome/actions/workflows/build_image.yml/badge.svg)](https://github.com/rosskouk/asknavidrome/actions/workflows/build_image.yml)


**AskNavidrome** is a Rust implementation of an Alexa Music Skill backed by a
Navidrome or other Subsonic-compatible music server.

The service exports Navidrome recordings to an Amazon Music catalog on startup
and at a configurable interval. Synchronization sends only new, changed, and
deleted records. The Music Skill supports Alexa's `GetPlayableContent`,
`Initiate`, and `GetNextItem` directives.

There are two runtime images:

- `Dockerfile` runs the long-lived catalog sync worker and a local HTTP endpoint.
  Keep its `/data` volume persistent so later syncs can calculate catalog deltas.
- `Dockerfile.lambda` packages the Music Skill request handler as an AWS Lambda
  custom runtime. Configure the Lambda ARN as the skill's endpoint in the Alexa
  Developer Console.

The HTTP endpoint is for local testing; Amazon Music Skills require a Lambda
endpoint. See the [deployment and configuration guide](https://mikaeldui.github.io/asknavidrome).