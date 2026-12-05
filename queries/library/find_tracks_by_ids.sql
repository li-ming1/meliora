-- 列集与 find_track_by_id.sql 逐列对齐（表格行预取与逐行读取取回同一组列）。
-- 模板语句：IN 的绑定槽由调用点填入
SELECT id, title, album_id, track_number, disc_number, duration,
       location, artist_names, disc_subtitle
FROM track
WHERE id IN ({})
