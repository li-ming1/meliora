-- 按 (title, mbid) 找专辑行，命中多个候选时取「最优行」而不是随便一行。
--
-- 候选从哪来：唯一键是 (title, artist_display_override, mbid)，所以同一张专辑
-- （title + mbid 相同）可以因为 album-artist tag 不同（`''` vs `'X'`）并存两行
-- ——写侧目前仍会产生这种分裂（见 GOVERNANCE 优化任务池的专辑身份条目）。
--
-- 为什么必须排序：无 ORDER BY 时 `fetch_one` 取到的是任一行（实际是 rowid 顺序），
-- 于是同一张专辑的展示歌手在两次扫描之间来回翻——哪一行先建，就一直是它。
-- 优先级：
--   1. 锚定行（$4 = 本曲上一次所属专辑）——重扫要落回原专辑，否则每次扫描都在
--      两行之间跳，专辑级操作（封面/统计）被劈开；
--   2. album-artist override 与本次读到的 tag 精确一致的行——无 tag（$3 = NULL）
--      时比较列是否为 `''`（写侧 COALESCE 的同一口径）；
--   3. 最小的 id——纯确定性兜底，保证同样的输入永远选同一行。
--
-- 注意：这只让选择可预测，不合并分裂出来的两行（合并属产品裁决）。
SELECT id
FROM album
WHERE title = $1
  AND mbid = $2
  AND (
      ($4 IS NOT NULL AND id = $4)
      OR mbid != 'none'
      OR artist_display_override = COALESCE($3, '')
  )
ORDER BY (id = $4) DESC,
         (artist_display_override = COALESCE($3, '')) DESC,
         id ASC
LIMIT 1;
