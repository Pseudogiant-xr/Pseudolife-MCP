### Changed (2027-01-01 — The local extractor takes 6.5 GB of disk instead of 17)

- The local extractor (`sidecar` and the `-fallback` modes) no longer builds an
  image with its 5.3 GB model inside, which Docker stored up to three times. It
  runs the llama.cpp project's own image, pinned by digest, and downloads the
  model once into the Docker volume `pseudolife-mcp_pseudolife_extractor_model`.
  A first install now needs 13 GB of free disk instead of 24, and takes about 11.
- `pseudolife-mcp update` and the installer move an existing extractor over
  without downloading the model again: they copy it out of the old image, start
  the extractor on the new one, ask it for one real extraction, and only then
  remove the old image and the model's copies in Docker's build cache. If the
  new one does not answer, the old one is started again. With less than 7.3 GB
  free, or with a model of your own in the image, everything stays as it is and
  the run says so. An image from 0.12.0 or earlier holds an earlier model, so
  there the current one is downloaded.
- Another model is now two lines in `ops/.env`
  (`PSEUDOLIFE_EXTRACTOR_MODEL_URL` and `PSEUDOLIFE_EXTRACTOR_MODEL_SHA256`)
  instead of a `build:` in `docker-compose.override.yml`. Such a `build:` keeps
  working while the image it built is there.
