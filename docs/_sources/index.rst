AskNavidrome
============

AskNavidrome is a Rust Alexa Music Skill backed by Navidrome or another
Subsonic-compatible server. It uploads a track catalog to Alexa, refreshes the
catalog on startup and at a configurable interval, and handles Alexa Music
Skill playback directives.

Amazon Music Skills use a Lambda endpoint; a directly exposed HTTP server is
not a valid Music Skill endpoint. The project provides a long-running Docker
service for catalog synchronization and local testing, and a ZIP package for
the Lambda Alexa directive handler. The ZIP deployment does not require ECR.
Each push to ``main`` builds the Docker image and creates a GitHub release with
the Lambda ZIP. Both use the same UTC timestamp and short-commit tag, such as
``20261220.181546-a1b2c3d``; the image also updates the ``latest`` tag.

Features
--------

* Export recordings with their artist and album relationships.
* Upload only added, changed, and deleted records after the initial catalog
  upload.
* Start synchronization when the Docker service starts and repeat it on a
  configurable schedule.
* Handle ``Alexa.Media.Search.GetPlayableContent``,
  ``Alexa.Media.Playback.Initiate``, and
  ``Alexa.Audio.PlayQueue.GetNextItem`` and
  ``Alexa.Audio.PlayQueue.GetPreviousItem``.
* Stream music directly from the configured HTTPS Navidrome URL.

Amazon account setup
--------------------

For the full Developer Console, LWA, catalog, and Lambda procedures, see the
:doc:`setup` guide.

#. Create an Alexa Music Skill in the Alexa Developer Console and select an
   AWS Lambda endpoint. Follow the
   `Music Skill setup guide <https://developer.amazon.com/en-US/docs/alexa/music-skills/steps-to-create-a-music-skill.html>`_.
#. Create a Login with Amazon security profile and a refresh token with the
   ``alexa::ask:catalogs:readwrite`` scope. Keep its client secret and refresh
   token private.
#. Create a catalog with type ``AMAZON.MusicRecording`` and usage
   ``AlexaMusic.Catalog.MusicRecording``. The sync service associates it with
   the Music Skill before its first upload. Record the skill and catalog IDs.
   See the
   `Catalog Management API guide <https://developer.amazon.com/en-US/docs/alexa/smapi/catalog-content-upload.html>`_.
#. Create the Lambda function as a ZIP package with the ``provided.al2023``
   runtime and the ``x86_64`` architecture. Set its ``NAVI_URL``,
   ``NAVI_USER``, and ``NAVI_PASS`` environment variables. The URL must be
   publicly reachable over HTTPS by Alexa-enabled devices.
#. Set the skill endpoint to the Lambda function ARN in the Developer Console.

The Lambda ZIP handles playback requests. Run the Docker synchronization
service separately with its persistent ``/data`` volume; it refreshes the
associated catalog on startup and at the configured interval. The catalog
state file tracks the previously uploaded records so removed tracks can be
sent with ``deleted: true`` rather than re-uploading the full library.

All playback requests use the single Navidrome account configured on the
service. This implementation does not provide customer account linking.

Run the catalog sync service
----------------------------

Set the environment below, then start the service:

.. code-block:: console

   cp .env.example .env
   # Edit .env and supply the Navidrome and Amazon values.
   docker compose up -d --build

The included Compose service exposes port 5000 for local directive testing.
Do not configure this HTTP address directly as the Alexa Music Skill endpoint;
use the Lambda ZIP package for that.

Configuration
-------------

The sync service requires:

.. list-table::
   :header-rows: 1

   * - Variable
     - Description
   * - ``NAVI_URL``
     - Public HTTPS URL of the Navidrome/Subsonic server.
   * - ``NAVI_USER``
     - Subsonic API username.
   * - ``NAVI_PASS``
     - Subsonic API password.
   * - ``NAVI_SKILL_ID``
     - Alexa Music Skill ID associated with the catalog.
   * - ``NAVI_CATALOG_ID``
     - Amazon catalog ID to update.
   * - ``NAVI_LWA_CLIENT_ID``
     - Login with Amazon security profile client ID.
   * - ``NAVI_LWA_CLIENT_SECRET``
     - Login with Amazon security profile client secret.
   * - ``NAVI_LWA_REFRESH_TOKEN``
     - LWA refresh token authorized for the catalog write scope.

Optional settings:

.. list-table::
   :header-rows: 1

   * - Variable
     - Default
     - Description
   * - ``NAVI_PORT``
     - URL's port
     - Override the port in ``NAVI_URL``.
   * - ``NAVI_API_PATH``
     - ``/rest``
     - Subsonic API path.
   * - ``NAVI_API_VER``
     - ``1.16.1``
     - Subsonic API version.
   * - ``NAVI_SYNC_INTERVAL_MINUTES``
     - ``360``
     - Minutes between catalog sync attempts.
   * - ``NAVI_DATA_DIR``
     - ``/data``
     - Directory for persistent catalog state.
   * - ``NAVI_LOCALE_COUNTRY``
     - ``US``
     - Catalog locale country code.
   * - ``NAVI_LOCALE_LANGUAGE``
     - ``en``
     - Catalog locale language.
   * - ``NAVI_HTTP_PORT``
     - ``5000``
     - Local HTTP listener port.
   * - ``NAVI_HTTP_HOST``
     - ``127.0.0.1``
     - Local HTTP listener address. Set to ``0.0.0.0`` inside Docker for port forwarding.

The Lambda runtime only needs ``NAVI_URL``, ``NAVI_USER``, and ``NAVI_PASS``
for music playback. Do not copy LWA credentials into the Lambda function unless
it is also being used to run catalog-sync events.

If catalog sync is run from Lambda instead of the Docker worker, invoke the
function on a schedule with the event source
``asknavidrome.catalog-sync`` and mount persistent storage at ``NAVI_DATA_DIR``
(for example, Amazon EFS). Lambda's temporary filesystem is not suitable for
the catalog snapshot.

Catalog synchronization
-----------------------

The first successful sync uploads the current library. Later runs compare
Navidrome's current tracks with the persisted snapshot and submit only changes.
The snapshot is saved only after Amazon reports successful ingestion. Keep the
Docker volume mounted and backed up; losing the snapshot causes the next run to
upload the whole catalog again.

Amazon limits a catalog to 500,000 entities. This service publishes recordings
as catalog entities and references their artist and album names. It does not
create separate artist, album, or playlist catalogs.

Alexa playback currently advances to the next or previous track on the
selected track's album. The Navidrome stream endpoint must be reachable from
the Echo device and support HTTPS streaming.

First-time setup
----------------

Follow the :doc:`setup` guide for step-by-step instructions to create the
Amazon skill and catalog, configure the sync worker, deploy the Lambda ZIP,
and test playback.

.. toctree::
   :maxdepth: 1

   setup

Build and deploy the Lambda ZIP
-------------------------------

Each push to ``main`` automatically creates a timestamp-and-commit release,
builds the GHCR image with that same tag, and attaches
``asknavidrome-lambda-<tag>-x86_64.zip`` to the release. No ECR repository is
needed. The action creates a GitHub Release; it does not deploy to AWS. See
:doc:`setup` for the Lambda configuration and update instructions.

To build the ZIP locally, use Docker Buildx:

.. code-block:: console

   docker buildx build --platform linux/amd64 --file Dockerfile.lambda \
     --target artifact --output type=local,dest=dist .

The local ZIP is written to ``dist/asknavidrome.zip``. For local development,
the standard Docker image runs the HTTP service and performs catalog syncs.
Run the Rust tests and formatter checks with:

.. code-block:: console

   cargo test
   cargo fmt -- --check
