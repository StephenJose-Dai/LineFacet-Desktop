//! Service numbers of well-known institutions (the same list as the phone app). Only the sender's number
//! counts, never the text of a message: anybody can write 【工商银行】 into a message, and a badge beside it
//! would make a scam look genuine.

/// (number, name, badge text, colour)
const ALL: &[(&str, &str, &str, u32)] = &[
    ("95588", "工商银行", "工", 0xc7000b),
    ("95533", "建设银行", "建", 0x0066b3),
    ("95599", "农业银行", "农", 0x009882),
    ("95566", "中国银行", "中", 0xb81c22),
    ("95559", "交通银行", "交", 0x1d2088),
    ("95580", "邮储银行", "邮", 0x007f3e),
    ("95555", "招商银行", "招", 0xc8152d),
    ("95558", "中信银行", "信", 0xd7000f),
    ("95595", "光大银行", "光", 0x6a1685),
    ("95568", "民生银行", "民", 0x0f7bbf),
    ("95528", "浦发银行", "浦", 0x0a3a82),
    ("95561", "兴业银行", "兴", 0x004186),
    ("95577", "华夏银行", "华", 0xe60012),
    ("95508", "广发银行", "广", 0xc7161d),
    ("95511", "中国平安", "平", 0xf05a23),
    ("95526", "北京银行", "京", 0xd7000f),
    ("95594", "上海银行", "沪", 0x1b3f8b),
    ("95574", "宁波银行", "甬", 0xf39800),
    ("95541", "渤海银行", "渤", 0x005bac),
    ("95516", "中国银联", "联", 0x00508e),
    ("10086", "中国移动", "移", 0x0085d0),
    ("10010", "中国联通", "联", 0xe60012),
    ("10000", "中国电信", "电", 0x0066b3),
    ("95188", "支付宝", "支", 0x1677ff),
    ("95118", "京东", "京", 0xe1251b),
    ("95338", "顺丰速运", "顺", 0x222222),
    ("95311", "中通快递", "中", 0x1e5fd6),
    ("95554", "圆通速递", "圆", 0x5b2d90),
    ("95543", "申通快递", "申", 0xe8611a),
    ("95546", "韵达快递", "韵", 0xd9a400),
    ("950616", "京东快递", "京", 0xe1251b),
    ("11183", "邮政 EMS", "邮", 0x00693e),
    ("12306", "铁路 12306", "铁", 0x1b6fc2),
    ("95583", "中国国航", "航", 0xc30d23),
    ("95530", "东方航空", "东", 0x003a7d),
    ("95539", "南方航空", "南", 0x0f7dc2),
    ("95519", "中国人寿", "寿", 0x007a4d),
    ("95518", "中国人保", "保", 0xd7000f),
    ("95500", "太平洋保险", "太", 0x0a56a5),
    ("95598", "国家电网", "电", 0x00706b),
    ("12123", "交管 12123", "交", 0x1a5fd0),
];

/// These also send from their own number with digits added, such as 1008611.
const EXTENDED: &[&str] = &["10086", "10010", "10000"];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Brand {
    pub number: &'static str,
    pub name: &'static str,
    pub text: &'static str,
    pub color: u32,
}

fn get(n: &str) -> Option<Brand> {
    ALL.iter().find(|b| b.0 == n).map(|b| Brand {
        number: b.0,
        name: b.1,
        text: b.2,
        color: b.3,
    })
}

/// The institution for a number as shown to the user (optionally with China's country code).
pub fn find(number: &str) -> Option<Brand> {
    let mut n: String = number
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    for code in ["+86", "0086"] {
        if let Some(r) = n.strip_prefix(code) {
            n = r.to_string();
            break;
        }
    }
    if let Some(b) = get(&n).or_else(|| n.strip_prefix("86").and_then(get)) {
        return Some(b);
    }
    if (6..=10).contains(&n.len()) && n.chars().all(|c| c.is_ascii_digit()) {
        for s in EXTENDED {
            if n.starts_with(s) {
                return get(s);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds() {
        assert_eq!(super::find("95588").unwrap().name, "工商银行");
        assert_eq!(super::find("+86 95588").unwrap().name, "工商银行");
        assert_eq!(super::find("1008611").unwrap().name, "中国移动");
        assert!(super::find("1202").is_none());
    }
}
