Set up AskNavidrome
===================

This guide walks through a first-time setup: create the Alexa Music Skill and
its catalog, start the catalog-sync service, deploy the Lambda ZIP, and test
playback. The shorter configuration reference is on the :doc:`index` page.

.. contents:: In this guide
   :local:
   :depth: 2

How the pieces fit together
---------------------------

AskNavidrome has two separate runtime components:

* The Docker service reads your Navidrome library and uploads catalog changes
  to Amazon. It syncs once at startup and then every
  ``NAVI_SYNC_INTERVAL_MINUTES``. Its ``/data`` volume stores the snapshot used
  to detect changes and deletions.
* The AWS Lambda function handles Alexa Music Skill requests. It looks up
  tracks in Navidrome and returns playback metadata. Alexa-enabled devices
  stream the audio directly from Navidrome; Lambda does not proxy the audio.

The local HTTP endpoint exposed by Docker is for development only. It is not a
valid endpoint for an Alexa Music Skill. Account linking is not implemented:
all customers use the single Navidrome account configured by the service.

Before you begin
----------------

You need:

* A Navidrome or Subsonic-compatible server with a user that can browse and
  stream your library.
* A stable, publicly reachable HTTPS URL for that server. Both Lambda and the
  Echo device must be able to reach it, and its TLS certificate must be valid.
  If Navidrome is behind a reverse proxy, make sure the Subsonic API and stream
  routes are forwarded.
* Docker Engine with the Docker Compose plugin for the sync service.
* Amazon Developer and AWS accounts, plus an Alexa-enabled device or the Alexa
  app for testing.
* The repository's default ``main`` branch enabled for GitHub Actions. A push
  to ``main`` creates a versioned release; the workflow needs permission to
  publish GitHub releases and GHCR images. These permissions are declared in
  the workflow. It does not need AWS credentials.

1. Create the skill and catalog
-------------------------------

Create an Alexa Music Skill
~~~~~~~~~~~~~~~~~~~~~~~~~~~

#. In the `Alexa Developer Console <https://developer.amazon.com/alexa/console/ask>`_,
   choose **Create Skill**.
#. Select **Music & Audio** as the experience and **Music** as the model.
   Choose the primary locale that matches the catalog locale you plan to use.
#. Set the skill name and other requested details. On the skill's **Endpoint**
   page, copy the Skill ID; the sync service needs it as ``NAVI_SKILL_ID``.
#. Keep the skill in development while setting up and testing. Follow Amazon's
   `Music Skill creation guide
   <https://developer.amazon.com/en-US/docs/alexa/music-skills/steps-to-create-a-music-skill.html>`_
   if the console flow changes.

Create Login with Amazon credentials
~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~

The catalog worker calls Amazon's Skill Management API (SMAPI), so it needs a
Login with Amazon (LWA) security profile and a refresh token:

#. In the `LWA console
   <https://developer.amazon.com/loginwithamazon/console/site/lwa/overview.html>`_,
   create a security profile using the same developer account that owns the
   skill. Use the LWA console supported by SMAPI.
#. Open the profile's **Web Settings** and add the redirect URLs required by
   the `ASK CLI token guide
   <https://developer.amazon.com/en-US/docs/alexa/smapi/get-access-token-smapi.html>`_
   to **Allowed Return URLs** (not **Allowed Origins**) if you use the CLI's
   no-browser flow.
#. Copy the profile's client ID and client secret. Use the ASK CLI to generate
   a refresh token for the ``alexa::ask:catalogs:readwrite`` scope, then
   authorize it with the Amazon developer account that owns the skill. The
   linked guide describes the token flow and the exact CLI options.
#. Store the **refresh token**, client ID, and client secret privately. The
   service uses the refresh token to obtain short-lived access tokens during
   syncs; an access token alone is not sufficient.

Treat the client secret and refresh token like passwords. Do not put them in
source control, issue comments, screenshots, or a public CI log.

Create the Amazon catalog
~~~~~~~~~~~~~~~~~~~~~~~~~

The application uploads records to a catalog but does not create the catalog
for you. Use the `Catalog Management API
<https://developer.amazon.com/en-US/docs/alexa/smapi/catalog-content-upload.html>`_
to create one under your developer account:

#. Find your vendor ID in the Amazon Developer Console's customer details.
#. With a current LWA access token authorized for the catalog write scope,
   call ``POST https://api.amazonalexa.com/v0/catalogs``. In this example,
   ``LWA_ACCESS_TOKEN`` is an environment variable in your current shell.
   Replace the vendor ID before running the request:

   .. code-block:: console

      curl --fail-with-body --request POST https://api.amazonalexa.com/v0/catalogs \
        --header "Authorization: Bearer ${LWA_ACCESS_TOKEN}" \
        --header "Content-Type: application/json" \
        --data '{
          "title": "AskNavidrome recordings",
          "type": "AMAZON.MusicRecording",
          "usage": "AlexaMusic.Catalog.MusicRecording",
          "vendorId": "your-vendor-id"
        }'

#. Save the returned catalog ID as ``NAVI_CATALOG_ID``. The sync service
   associates the catalog with the configured skill before its first upload;
   you do not need to upload catalog records manually.

2. Configure and start catalog sync
-----------------------------------

From the repository root, create a private environment file:

.. code-block:: console

   cp .env.example .env

Edit ``.env`` and set these required values:

.. code-block:: text

   NAVI_URL=https://music.example.com
   NAVI_USER=your-navidrome-user
   NAVI_PASS=your-navidrome-password
   NAVI_SKILL_ID=your-alexa-skill-id
   NAVI_CATALOG_ID=your-amazon-catalog-id
   NAVI_LWA_CLIENT_ID=your-lwa-client-id
   NAVI_LWA_CLIENT_SECRET=your-lwa-client-secret
   NAVI_LWA_REFRESH_TOKEN=your-lwa-refresh-token
   NAVI_LOCALE_COUNTRY=US
   NAVI_LOCALE_LANGUAGE=en
   NAVI_SYNC_INTERVAL_MINUTES=360

Replace the example values; do not paste literal placeholders. ``NAVI_URL``
must use HTTPS and should be the public base URL of Navidrome (include a
reverse-proxy path prefix if you use one). The locale must match the skill's
primary locale. The example interval is six hours; set it to a positive number
of minutes that suits your library and Amazon's catalog update needs.

The repository ignores ``.env``. Keep it readable only by the account running
Docker, and do not commit it. The Lambda function does not need the LWA or
catalog variables for playback; those belong on the sync service.

Validate the Compose configuration and start the service:

.. code-block:: console

   docker compose config --quiet
   docker compose up -d --build
   docker compose ps
   docker compose logs -f navisonic

The initial sync starts automatically. Watch the ``navisonic`` logs for a
successful Navidrome connection and an ``Uploaded ... catalog changes`` or
``Navidrome catalog is up to date`` message. Amazon can take time to ingest a
large initial catalog; the service waits for the upload result and logs
validation failures.

Compose stores the sync snapshot in the named ``navidrome-catalog`` volume
mounted at ``/data``. Keep this volume when upgrading or restarting the
container. ``docker compose down`` preserves it; do not use
``docker compose down -v`` unless you intentionally want to erase the snapshot.
If the snapshot is lost, the next sync treats the library as a first upload.

Compose binds its local test endpoint to ``127.0.0.1:5000``. Do not expose this
port publicly or enter it as the Alexa skill endpoint.

3. Build and configure the Lambda ZIP
-------------------------------------

Create a release package
~~~~~~~~~~~~~~~~~~~~~~~~

Each push to ``main`` runs the **Container and Lambda Release** GitHub Action.
It publishes the Docker image to GHCR and creates a GitHub Release with a
version tag based on UTC build time and the short commit SHA, for example
``20261220.181546-a1b2c3d``. The release asset is named
``asknavidrome-lambda-<tag>-x86_64.zip``. The action creates the GitHub tag and
release automatically; you do not need to create a version tag yourself.

Open the repository's **Releases** page and download the ZIP asset from the
latest release. If you are setting up a fork, push a commit to its ``main``
branch first and confirm the workflow completed successfully. The action only
builds and publishes the package; it does **not** upload code to your AWS
account.

Create the AWS Lambda function
~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~

#. In AWS, create an IAM role trusted by Lambda with the
   ``AWSLambdaBasicExecutionRole`` policy so the function can write its logs.
#. Create a new Lambda function with package type **Zip**, runtime
   ``provided.al2023``, architecture **x86_64**, and handler ``bootstrap``.
   Amazon's Music Skill setup currently uses the **US East (N. Virginia)**
   region; follow the current `Amazon setup guide
   <https://developer.amazon.com/en-US/docs/alexa/music-skills/steps-to-create-a-music-skill.html>`_
   if that requirement changes.
#. Upload the downloaded ``asknavidrome-lambda-<tag>-x86_64.zip`` in the
   function's **Code** tab. The ZIP contains the executable ``bootstrap`` at
   its root. Do not create this function as a container image; Lambda cannot
   convert an existing image function to ZIP package type.
#. In **Configuration > Environment variables**, set:

   * ``NAVI_URL`` — the same public HTTPS Navidrome URL used by the sync worker.
   * ``NAVI_USER`` and ``NAVI_PASS`` — the Navidrome account used for playback.

   Restrict who can view or change these environment variables. Do not add the
   LWA client secret or refresh token unless you intentionally run catalog
   sync events from Lambda.
#. Add an **Alexa Skills Kit** trigger to the Lambda function. Enable Skill ID
   verification and enter the Skill ID copied earlier. This limits invocations
   to your skill.
#. Copy the Lambda function ARN for the next step.

The function must be able to make outbound HTTPS requests to Navidrome. If you
attach it to a VPC, configure outbound internet access (for example, through a
NAT gateway). Separately, the Echo device must be able to reach Navidrome's
stream URL directly; Lambda network access does not provide that access.

4. Connect and test the skill
-----------------------------

#. Return to the skill in the Alexa Developer Console and open **Endpoint**.
   Set the default endpoint to the Lambda ARN and save.
#. Enable the skill for testing in the developer console for the configured
   locale.
#. After the catalog upload succeeds, test with the Alexa app or an
   Alexa-enabled device signed in to the developer account that owns the skill.
   Try requesting a track by title or artist and confirm audio streams.

If Alexa recognizes a recording but cannot play it, test the Navidrome URL
from outside your home network. The Echo must be able to reach the HTTPS
streaming endpoint directly, and the certificate must be trusted.

5. Update the Lambda after a code change
----------------------------------------

Pushing to ``main`` creates a new tagged release and ZIP, but does not deploy
that ZIP to AWS. Download the latest asset and upload it to your existing ZIP
function. With GitHub CLI and AWS CLI configured, you can run this from a
checkout of the repository:

.. code-block:: console

   TAG="$(gh release view --json tagName --jq .tagName)"
   ASSET="asknavidrome-lambda-${TAG}-x86_64.zip"
   gh release download "$TAG" --pattern "$ASSET"
   aws lambda update-function-code \
     --function-name asknavidrome \
     --zip-file "fileb://${ASSET}"

The AWS identity used by the CLI needs permission to update that function.
If the Alexa endpoint points to a Lambda alias or published version rather
than the unqualified function ARN, update the alias/version as part of your
deployment too.

Configuration reference
-----------------------

The complete list of required and optional environment variables, including
Subsonic API, locale, sync interval, and local HTTP settings, is on the
:doc:`index` page.

Catalog sync details
--------------------

The first successful sync uploads the current library. Later runs upload only
new or changed recordings and tombstones for removed recordings. The snapshot
is written only after Amazon reports successful ingestion. Keep the named
Docker volume backed up. If it is lost, the next sync performs a full upload.

The service publishes track records with artist and album references; it does
not create separate artist, album, or playlist catalogs. Amazon limits the
catalog to 500,000 entities, and this implementation rejects a library above
that limit. The current upload is a single part and must remain below Amazon's
5 GB single-part limit.

The Docker worker is the recommended place for scheduled catalog sync. An
advanced Lambda-based sync can be invoked with the event
``{"source":"asknavidrome.catalog-sync"}``, but it requires the LWA/catalog
environment variables and durable storage mounted at ``NAVI_DATA_DIR`` (for
example, Amazon EFS). Lambda's temporary filesystem is not persistent.

Troubleshooting
---------------

* **The container exits immediately:** check that every required value in
  ``.env`` is filled in, then run ``docker compose config --quiet`` and inspect
  ``docker compose logs navisonic``.
* **Navidrome requests fail:** verify the URL, port, reverse-proxy route, user,
  and password. From the host, confirm the public HTTPS address is reachable.
* **Catalog upload is unauthorized or forbidden:** verify that the LWA refresh
  token was authorized for ``alexa::ask:catalogs:readwrite`` and that the
  client ID/secret, Skill ID, catalog ID, and vendor account belong together.
* **Catalog upload fails validation or Alexa finds no tracks:** check that the
  catalog has the recording type and matching usage above, that its locale
  matches the skill locale, and that the upload completed successfully in the
  worker logs.
* **Alexa finds a track but cannot play it:** confirm the Echo can reach the
  public HTTPS Navidrome stream URL; a Lambda-to-Navidrome connection alone is
  not enough.
* **Every sync looks like a full upload:** confirm Compose still has the
  ``navidrome-catalog`` volume mounted at ``/data``.
* **Lambda reports an initialization error:** confirm the function is ZIP
  package type, uses ``provided.al2023`` and ``x86_64``, and that the ZIP has
  an executable named ``bootstrap`` at the archive root.

For lower-level development, run the Rust tests and formatter checks from the
repository root:

.. code-block:: console

   cargo test --locked
   cargo fmt -- --check
