// src-tauri/src/log_bridge.rs
//
// 把 log crate 的记录转给 tracing。
//
// 一些依赖只接了 log（notify、image 等），应用的日志却走 tracing。不接过来的话，这些
// 库报的错不会出现在任何地方：notify 在 Windows 上通知缓冲区溢出之后，会把出事的那个
// 监听悄悄注销，只写一条 log::error!（见 scanner::supervisor.rs 的文件头）。
//
// 用 tracing-log：target 是运行时的值，tracing 的宏只接受常量 target。

use tracing_log::log;

/// 安装桥接：依赖库里只接了 log 的那些库报的 warn / error 也进 tracing。
///
/// 全局只能装一个 logger：已经装过（或别的组件先装了）就不再装，只记一条日志。
pub fn install() {
    // 依赖库的 debug / trace 多得没法看（notify 每个事件一条），只接 info 及以上。
    let installed = tracing_log::LogTracer::builder()
        .with_max_level(log::LevelFilter::Info)
        .init();
    if let Err(e) = installed {
        tracing::warn!("log records are not bridged to tracing: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 全局只能装一次：第二次不 panic，只是不再装。装上之后 log 的记录还要过 tracing
    /// 订阅者这一关：没有订阅者、或者订阅者不关心的级别，log 这边也不处理。
    #[test]
    fn installing_twice_is_harmless_and_the_subscriber_still_filters() {
        install();
        install();
        assert!(
            !log::log_enabled!(log::Level::Warn),
            "no subscriber on this thread: nothing is logged"
        );

        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_test_writer()
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        assert!(log::log_enabled!(log::Level::Error));
        assert!(log::log_enabled!(log::Level::Warn));
        assert!(
            !log::log_enabled!(log::Level::Info),
            "the subscriber does not want info"
        );
    }
}
