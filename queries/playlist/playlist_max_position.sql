-- 批量追加块的起点：add_track.sql 恒取 MAX(position)+1，块内逐条 +1 连续排布
SELECT COALESCE(MAX(position), 0) FROM playlist_item WHERE playlist_id = ?;
