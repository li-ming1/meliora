-- 把目标位及其后的行整体后移 ?（块长），给搬入的块让位。
-- (playlist_id, position) 只有普通索引，平移的中间态没有唯一约束冲突
UPDATE playlist_item SET position = position + ? WHERE playlist_id = ? AND position >= ?;
