# Following, tags, chunks and grouped search

Implements the parts of the approved mock that had no code behind them.

1. `following.rs`: group cached feed items into shows; follow, unfollow and pick; group search hits.
2. Poll: cache every item of a filterless feed, stage items owned by followed shows, try the best release first.
3. UI: Following views in the Feeds tab, tag filter in Torrents, piece map in Chunks, chips and grouped results in Search.
4. Tests in `app/tests/following.rs`.

Not included: the mock's status filters (Downloading, Seeding, Finished, Needs attention) and its extra Settings sections.
