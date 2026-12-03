use serde::{Deserialize, Serialize};

/// 参数标识。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ParamId(pub String);

impl From<&str> for ParamId {
    fn from(s: &str) -> Self {
        ParamId(s.to_string())
    }
}

impl From<String> for ParamId {
    fn from(s: String) -> Self {
        ParamId(s)
    }
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// 参数元信息。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamInfo {
    pub id: ParamId,
    pub name: String,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub automatable: bool,
    /// 显示单位（如 `Hz` / `dB` / `ms` / `%`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// 参数所属分组/模块路径（如 `Oscillator/Filter`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// 离散档数（`1` = 开关，`n` = `n+1` 档，`None` = 连续）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_count: Option<u32>,
    /// 离散/枚举参数各档位的显示名（从 0 起）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub value_labels: Vec<String>,
    /// 是否为插件自身声明的旁通开关。
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_bypass: bool,
    /// 是否为隐藏参数。
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_hidden: bool,
}

impl ParamInfo {
    /// 构造只有基础字段的参数元信息（附加元数据留空）。
    pub fn basic(
        id: impl Into<ParamId>,
        name: impl Into<String>,
        min: f32,
        max: f32,
        default: f32,
        automatable: bool,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            min,
            max,
            default,
            automatable,
            unit: None,
            group: None,
            step_count: None,
            value_labels: Vec::new(),
            is_bypass: false,
            is_hidden: false,
        }
    }
}

/// 第三方或内置插件提供的出厂预设条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactoryPreset {
    /// 在本插件预设目录中的顺序下标（传给 `Plugin::load_factory_preset`）。
    pub index: usize,
    /// 插件内部的单元/程序列表 id（VST3 `unit_id`、AU `preset.number`；其他格式为 0）。
    pub unit_id: i32,
    /// 预设显示名。
    pub name: String,
    /// CLAP preset-discovery 位置或文件 URI（如有）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// CLAP preset-load 用的 load_key（如有）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_key: Option<String>,
}
