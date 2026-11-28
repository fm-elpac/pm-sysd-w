//! IPC 监听绑定 / 初始化.

use log::debug;

use crate::{
    conf::limit::SysdLimit,
    pa::{Instance, IpcAcl, SysdListener},
    sysd::SysdError,
};

/// 绑定主监听器与 (可选的) 只读监听器, 同时完成实例唯一性检测.
///
/// 成功后即持有监听器, 防止 TOCTOU. 返回 (主监听器, 只读监听器).
pub fn bind(
    instance: &Instance,
    limit: &SysdLimit,
) -> Result<(SysdListener, Option<SysdListener>), SysdError> {
    let transport = instance.transport();
    let acl = if *instance == Instance::System {
        IpcAcl::System
    } else {
        IpcAcl::CurrentUser
    };
    let listener = SysdListener::bind(&transport, acl, limit.ipc()).map_err(|e| {
        SysdError::Msg(
            t!(
                "sysd.err_instance_bind",
                name = instance.name(),
                transport = transport,
                err = e
            )
            .to_string(),
        )
    })?;

    // Windows: --system 实例另外创建只读 (_ro) 命名管道.
    // 创建 ro 管道也是实例唯一性检测的一部分, 失败同样退出.
    let ro_listener = match instance.ro_transport() {
        Some(ro_transport) => Some(
            SysdListener::bind(&ro_transport, IpcAcl::SystemReadOnly, limit.ipc()).map_err(
                |e| {
                    SysdError::Msg(
                        t!(
                            "sysd.err_instance_bind",
                            name = instance.name(),
                            transport = ro_transport,
                            err = e
                        )
                        .to_string(),
                    )
                },
            )?,
        ),
        None => None,
    };

    debug!(
        "pm-sysd-init `{}` listening on `{}`",
        instance.name(),
        transport
    );
    Ok((listener, ro_listener))
}
