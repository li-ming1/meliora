-- json_each key 是原始顺序的零基序号；分块时调用点给位置基准加分块偏移。
WITH new_tracks(track_id, ordinal) AS (
    SELECT CAST(value AS INTEGER), CAST(key AS INTEGER) + 1
    FROM json_each(?)
)
INSERT INTO playlist_item(playlist_id, track_id, position)
SELECT ?, new_tracks.track_id, ? + new_tracks.ordinal
FROM new_tracks
RETURNING id, track_id
