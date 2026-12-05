-- $2 为 NULL（专辑内混入完全无 artist tag 的文件，display_override =
-- album_artist.or(artist) 为 None）时保留专辑现有 override——与调用点
-- albums.rs 的注释及 sort tag 侧「无 tag 不清空」语义对齐；此前
-- COALESCE($2, '') 会把已有 override 清成空串，专辑展示名随扫描顺序摆动。
--
-- NOT EXISTS 守卫：唯一键是 (title, artist_display_override, mbid)，同一张专辑
-- 可能因 album-artist tag 不同并存两行（见 GOVERNANCE 优化任务池的专辑身份条目）。
-- 本曲带 tag `X` 而锚定（previous_album_id）落在 `''` 行时，get_album_id 按锚定优先
-- 返回 `''` 行，这次写入就成了「把 `''` 行改成 `X`」——`X` 行已占着该唯一键，直接写
-- 会报 UNIQUE constraint failed，错误经调用点的 `?` 冒出去等于那首曲目每次扫描都
-- 写入失败。两行是否合并属产品裁决；定案前先保住写入：撞键即跳过（该行保持原值，
-- 本曲的 tag 不落到它上面），不冲突的写入照旧生效。
UPDATE album
SET artist_display_override = COALESCE($2, artist_display_override)
WHERE id = $1
  AND NOT EXISTS (
      SELECT 1
      FROM album other
      WHERE other.id != album.id
        AND other.title = album.title
        AND other.mbid = album.mbid
        AND other.artist_display_override = COALESCE($2, album.artist_display_override)
  );
