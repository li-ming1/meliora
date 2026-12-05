-- 模板语句：IN 的绑定槽由调用点填入。分块调用时每块按自己的完整大小计数
-- （各块互不相交，等价于对整批做一次 COUNT）
SELECT COUNT(DISTINCT track_id) FROM playlist_item
WHERE playlist_id = ? AND track_id IN ({});
