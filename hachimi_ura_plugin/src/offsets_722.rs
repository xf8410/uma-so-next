// offsets_722.rs — 722 (versionCode 722 / versionName 2.34.0, 日服 Android) 采集点常量
// 来源: uma-722-decompile/OFFSET-UPDATE.md + v722-offset-update-methods.tsv (实读 methodPointers)
// 纪律: 运行时按名解析优先; 本表仅作哈希门禁后的 fallback/对照, 禁止单一 delta 外推.
// 使用前必须核 libil2cpp.so SHA-256 == EXPECTED_SO_SHA256, 不一致整表停用.

pub const EXPECTED_SO_SHA256: &str =
    "beb7a3850ce3669b1770f9d1be6e8302aa81c5354d6bf06e6aeb59037077e271";
pub const CLIENT_VERSION_CODE: u32 = 722;
pub const CLIENT_VERSION_NAME: &str = "2.34.0";

// (类, 方法, 参数个数, index722, rva722) — sniff 五点 + 场景解压/回放
pub const CAPTURE_POINTS_722: &[(&str, &str, usize, u32, usize)] = &[
    ("Gallop.HttpHelper", "CompressRequest", 1, 174942, 0x98f7dc8),
    ("Gallop.HttpHelper", "DecompressResponse", 1, 174943, 0x98f8024),
    ("Cute.Http.WWWRequest", "Post", 3, 339251, 0x4b3c14c),
    ("Gallop.Cryptographer", "MakeMd5", 1, 172683, 0x9887fac),
    ("Gallop.Cryptographer", "ComputeHash", 1, 172682, 0x988a0d8),
    ("Gallop.CompressUtil", "UnCompress", 1, 112918, 0x8e3a62c),
    ("Gallop.CompressUtil", "Compress", 1, 112917, 0x8e3a2dc),
    ("StandaloneSimulator.RaceSimulateData", "Deserialize", 1, 1313, 0x74adcdc),
    ("StandaloneSimulator.RaceSimulateData", "DeserializeHeader", 1, 1314, 0x74af878),
];

// race_scenario 字段偏移 (722=719, 漂移 0; 全 42 宿主见 v722-offset-update.json)
pub const RACE_SERIALIZED_PARAM_RACE_SCENARIO_OFFSET: usize = 56; // Gallop.RaceSerializedParam, size 80
pub const SINGLE_MODE_RACE_START_COMMON_RACE_SCENARIO_OFFSET: usize = 24;
pub const ROOM_MATCH_RACE_START_COMMON_RACE_SCENARIO_OFFSET: usize = 16;
pub const RACE_RESULT_INFO_RACE_SCENARIO_OFFSET: usize = 48;
pub const SINGLE_MODE_LOAD_COMMON_RACE_SCENARIO_OFFSET: usize = 80;

// RaceSimulateData 字段偏移 (722=719)
pub const RACE_SIMULATE_DATA_HEADER_OFFSET: usize = 16;
pub const RACE_SIMULATE_DATA_FRAME_LIST_OFFSET: usize = 24;
pub const RACE_SIMULATE_DATA_HORSE_RESULT_OFFSET: usize = 32;
pub const RACE_SIMULATE_DATA_HORSE_NUM_OFFSET: usize = 48;
pub const RACE_SIMULATE_DATA_LAST_FRAME_IDX_OFFSET: usize = 56;
