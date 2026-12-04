-- 认领跟着文件夹里剩下的曲目走：旧文件夹已经空了（整目录改名）才搬认领。
-- 单文件搬迁时旧文件夹仍有曲目，认领留在原处——否则同专辑其余曲目下次重读时
-- 会命中 `album_path_still_populated` 并被判成重复副本，整张专辑被拒。
UPDATE album_path SET path = $1
WHERE path = $2
  AND NOT EXISTS (SELECT 1 FROM track WHERE folder = $2);
