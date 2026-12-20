# AskNavidrome

[![Documentation Generator](https://github.com/rosskouk/asknavidrome/actions/workflows/build_sphinx_docs.yml/badge.svg?branch=main)](https://github.com/rosskouk/asknavidrome/actions/workflows/build_sphinx_docs.yml) [![Container and Lambda Release](https://github.com/rosskouk/asknavidrome/actions/workflows/build_image.yml/badge.svg?branch=main)](https://github.com/rosskouk/asknavidrome/actions/workflows/build_image.yml)


**AskNavidrome** is a Rust implementation of an Alexa Music Skill backed by a
Navidrome or other Subsonic-compatible music server.

The service exports Navidrome recordings to an Amazon Music catalog on startup
and at a configurable interval. Synchronization sends only new, changed, and
deleted records. The Music Skill supports Alexa's `GetPlayableContent`,
`Initiate`, and `GetNextItem` directives.

The project has a long-running sync container and a ZIP-based Lambda deployment:

- `Dockerfile` runs the long-lived catalog sync worker and a local HTTP endpoint.
  Keep its `/data` volume persistent so later syncs can calculate catalog deltas.
- Each push to `main` builds the image and creates a Lambda ZIP release. The
  same UTC timestamp and short-commit tag (for example
  `20261220.181546-a1b2c3d`) versions the GHCR image and GitHub release; the
  image also updates the `latest` tag.
- `Dockerfile.lambda` builds a Linux x86_64 ZIP package for the AWS Lambda
  custom runtime. The release includes the ZIP as an asset and does not require
  ECR.

The HTTP endpoint is for local testing; Amazon Music Skills require a Lambda
endpoint. Create the Lambda function as a ZIP package with the `provided.al2023`
runtime, then configure its ARN as the skill endpoint in the Alexa Developer
Console. Existing image-based Lambda functions can't be converted to ZIP
functions; create a new function. See the
[step-by-step setup guide](https://mikaeldui.github.io/asknavidrome/setup.html).

## Setup overview

1. Create the Alexa Music Skill, LWA credentials, and recording catalog as
   described in the [setup guide](https://mikaeldui.github.io/asknavidrome/setup.html).
2. Fill in `.env` from `.env.example`, then run `docker compose up -d --build`
   to start the catalog sync worker.
3. Push to `main`. GitHub Actions creates a version-tagged release containing
   the Lambda ZIP and publishes the matching GHCR image.
4. Create a ZIP-type Lambda function, upload the release ZIP, and set its ARN
   as the Music Skill endpoint. The workflow does not deploy to AWS
   automatically; the full guide includes update commands and testing steps.

## Publishing documentation

In the repository's **Settings > Pages**, set **Build and deployment > Source**
to **GitHub Actions**. The documentation workflow builds and deploys Sphinx on
pushes to `main` and can also be run manually. It publishes the build artifact
directly without committing generated files.