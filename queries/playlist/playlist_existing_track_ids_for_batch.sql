-- Query only membership candidates from the requested batch.
SELECT track_id FROM playlist_item
WHERE playlist_id = ? AND track_id IN ({})
