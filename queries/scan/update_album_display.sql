-- 展示歌手的写入规则，与 sort tag 侧一致（`artist_sort_tag` 只在本曲带 album-artist
-- sort tag 时才写，见 albums.rs）：
--   · $3 = 本曲带明确的 album-artist tag：以它为准（retag 之后同步展示名）；
--   · 否则 $2 是回退值（track artist），只用来填空，不覆盖已有的展示名。此前回退值
--     照写：一张专辑里部分曲目带 tag、部分不带时，展示歌手取决于本批最后写的是
--     哪一首——带 tag 的曲目说专辑歌手是 X，不带 tag 的那首会把整张专辑改成自己的
--     曲目歌手；
--   · $2 为 NULL（连 artist tag 都没有）时保留专辑现有 override（COALESCE）。
--
-- NOT EXISTS 守卫：唯一键是 (title, artist_display_override, mbid)，同一张专辑
-- 可能因 album-artist tag 不同并存两行（见 GOVERNANCE 优化任务池的专辑身份条目）。
-- 本曲带 tag `X` 而锚定（previous_album_id）落在 `''` 行时，get_album_id 按锚定优先
-- 返回 `''` 行，这次写入就成了「把 `''` 行改成 `X`」——`X` 行已占着该唯一键，直接写
-- 会报 UNIQUE constraint failed，错误经调用点的 `?` 冒出去等于那首曲目每次扫描都
-- 写入失败。两行不合并（专辑身份含展示名是有意设计）：撞键即跳过（该行保持原值，
-- 本曲的 tag 不落到它上面），不冲突的写入照旧生效。守卫比较的是「这次要写成的值」，
-- 与 SET 是同一个 CASE：回退值不改写时它恒等于现有值，守卫自然放行。
UPDATE album
SET artist_display_override = CASE
        WHEN $3 OR artist_display_override = '' THEN COALESCE($2, artist_display_override)
        ELSE artist_display_override
    END
WHERE id = $1
  AND NOT EXISTS (
      SELECT 1
      FROM album other
      WHERE other.id != album.id
        AND other.title = album.title
        AND other.mbid = album.mbid
        AND other.artist_display_override = CASE
            WHEN $3 OR album.artist_display_override = ''
                THEN COALESCE($2, album.artist_display_override)
            ELSE album.artist_display_override
        END
  );
