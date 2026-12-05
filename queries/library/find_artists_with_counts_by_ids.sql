-- 列集与 find_artist_with_counts_by_id.sql 逐列对齐（表格行预取与逐行读取取回同一组列）。
-- 模板语句：IN 的绑定槽由调用点填入
SELECT a.id, a.name,
       (SELECT COUNT(*) FROM album_artist aa WHERE aa.artist_id = a.id) AS album_count,
       (SELECT COUNT(*) FROM track t
        JOIN album_artist aa ON t.album_id = aa.album_id
        WHERE aa.artist_id = a.id)
       + (SELECT COUNT(*) FROM track_artist ta WHERE ta.artist_id = a.id) AS track_count
FROM artist a
WHERE a.id IN ({})
