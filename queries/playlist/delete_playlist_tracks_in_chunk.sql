-- 模板语句：IN 的绑定槽由调用点填入。各块共用同一个事务，整批全成或全废
DELETE FROM playlist_item WHERE playlist_id = ? AND track_id IN ({});
