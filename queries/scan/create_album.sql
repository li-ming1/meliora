-- 专辑元数据同理「无 tag 不清空」（`update_album_display.sql` 头部同一契约）：
-- 重扫时没带 tag 的那条曲目不得把已有的发行日期/厂牌/目录号/ISRC 抹掉。
INSERT INTO album (title, title_sortable, artist_display_override, artist_sort, artist_sort_tag, release_date, date_precision, label, catalog_number, isrc, mbid, vinyl_numbering)
    VALUES ($1, $2, COALESCE($3, ''), $4, $4, $5, $6, $7, $8, $9, $10, $11)
    ON CONFLICT (title, artist_display_override, mbid) DO UPDATE SET
        title = EXCLUDED.title,
        title_sortable = EXCLUDED.title_sortable,
        artist_display_override = EXCLUDED.artist_display_override,
        artist_sort = COALESCE(EXCLUDED.artist_sort_tag, album.artist_sort),
        artist_sort_tag = EXCLUDED.artist_sort_tag,
        release_date = COALESCE(EXCLUDED.release_date, album.release_date),
        date_precision = COALESCE(EXCLUDED.date_precision, album.date_precision),
        label = COALESCE(EXCLUDED.label, album.label),
        catalog_number = COALESCE(EXCLUDED.catalog_number, album.catalog_number),
        isrc = COALESCE(EXCLUDED.isrc, album.isrc),
        mbid = EXCLUDED.mbid,
        vinyl_numbering = vinyl_numbering OR EXCLUDED.vinyl_numbering
    RETURNING id;
