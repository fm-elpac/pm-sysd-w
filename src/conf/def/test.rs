//! conf::def 模块测试.

use serde_json::{from_value, json, to_value};

use super::{RestartPolicy, ServiceType, UnitType};

#[test]
fn enum_as_str() {
    assert_eq!(UnitType::Service.as_str(), "service");
    assert_eq!(UnitType::Timer.as_str(), "timer");
    assert_eq!(UnitType::Target.as_str(), "target");
    assert_eq!(ServiceType::Simple.as_str(), "simple");
    assert_eq!(ServiceType::Oneshot.as_str(), "oneshot");
    assert_eq!(RestartPolicy::No.as_str(), "no");
    assert_eq!(RestartPolicy::Always.as_str(), "always");
    assert_eq!(RestartPolicy::OnFailure.as_str(), "on-failure");
}

#[test]
fn serde_enum_kebab_case() {
    // 枚举序列化使用 kebab-case (见 def/mod.rs 的 serde rename_all).
    assert_eq!(to_value(UnitType::Service).unwrap(), json!("service"));
    assert_eq!(to_value(UnitType::Timer).unwrap(), json!("timer"));
    assert_eq!(to_value(UnitType::Target).unwrap(), json!("target"));

    assert_eq!(to_value(ServiceType::Simple).unwrap(), json!("simple"));
    assert_eq!(to_value(ServiceType::Oneshot).unwrap(), json!("oneshot"));

    assert_eq!(to_value(RestartPolicy::No).unwrap(), json!("no"));
    assert_eq!(to_value(RestartPolicy::Always).unwrap(), json!("always"));
    assert_eq!(
        to_value(RestartPolicy::OnFailure).unwrap(),
        json!("on-failure")
    );

    assert_eq!(
        from_value::<UnitType>(json!("service")).unwrap(),
        UnitType::Service
    );
    assert_eq!(
        from_value::<ServiceType>(json!("oneshot")).unwrap(),
        ServiceType::Oneshot
    );
    assert_eq!(
        from_value::<RestartPolicy>(json!("on-failure")).unwrap(),
        RestartPolicy::OnFailure
    );
}
