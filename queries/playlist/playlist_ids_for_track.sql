-- 一个曲目已在的全部歌单；(playlist_id, track_id) 唯一，不会重复出行
SELECT playlist_id FROM playlist_item WHERE track_id = ?;
