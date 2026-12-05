-- 列集与 find_album_metadata_by_id.sql 逐列对齐（表格行预取与逐行读取取回同一组列）。
-- 模板语句：IN 的绑定槽由调用点填入
SELECT
    id,
    title,
    title_sortable,
    NULLIF(artist_display_override, '') AS artist_display_override,
    release_date,
    date_precision,
    created_at,
    label,
    catalog_number,
    isrc,
    vinyl_numbering
FROM album
WHERE id IN ({})
