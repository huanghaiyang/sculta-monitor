//! 轻量 GLB（glTF 2.0 二进制）解析：只读 JSON 块，统计节点/网格/顶点/三角面/包围盒。

use crate::model::GlbStats;

fn find_json_chunk(bytes: &[u8]) -> Result<&[u8], String> {
    if bytes.len() < 20 {
        return Err("文件过小，不是合法 GLB".into());
    }
    if &bytes[0..4] != b"glTF" {
        return Err("缺少 glTF 魔数".into());
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if version != 2 {
        return Err(format!("不支持的 GLB 版本 {version}"));
    }
    let total = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    let end = total.min(bytes.len());
    let mut off = 12usize;
    while off + 8 <= end {
        let clen = u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]) as usize;
        let ctype = &bytes[off + 4..off + 8];
        let start = off + 8;
        let stop = start.saturating_add(clen).min(end);
        if ctype == b"JSON" {
            return Ok(&bytes[start..stop]);
        }
        off = start.saturating_add(clen);
        // chunk 数据按 4 字节对齐（长度本身已含 padding，这里只做保险对齐）
        let pad = (4 - (off % 4)) % 4;
        off += pad;
        if clen == 0 && ctype != b"BIN\0" {
            break;
        }
    }
    Err("未找到 JSON 块".into())
}

pub fn parse_glb(bytes: &[u8]) -> Result<GlbStats, String> {
    let json_bytes = find_json_chunk(bytes)?;
    let v: serde_json::Value =
        serde_json::from_slice(json_bytes).map_err(|e| format!("JSON 块解析失败: {e}"))?;
    let mut s = GlbStats::default();
    s.generator = v
        .pointer("/asset/generator")
        .and_then(|x| x.as_str())
        .map(|x| x.to_string());
    s.nodes = v["nodes"].as_array().map(|a| a.len()).unwrap_or(0);
    s.meshes = v["meshes"].as_array().map(|a| a.len()).unwrap_or(0);
    s.materials = v["materials"].as_array().map(|a| a.len()).unwrap_or(0);
    if let Some(nodes) = v["nodes"].as_array() {
        for n in nodes.iter().take(32) {
            if let Some(name) = n["name"].as_str() {
                if !name.is_empty() {
                    s.node_names.push(name.to_string());
                }
            }
        }
    }
    if let Some(ext) = v["extensionsUsed"].as_array() {
        for e in ext {
            if let Some(x) = e.as_str() {
                s.extensions.push(x.to_string());
            }
        }
    }

    let accessors = v["accessors"].as_array();
    let mut bmin = [f64::INFINITY; 3];
    let mut bmax = [f64::NEG_INFINITY; 3];
    let mut has_bbox = false;

    if let (Some(meshes), Some(accessors)) = (v["meshes"].as_array(), accessors) {
        for m in meshes {
            let Some(prims) = m["primitives"].as_array() else { continue };
            for p in prims {
                s.primitives += 1;
                let attrs = &p["attributes"];
                let pos_idx = attrs["POSITION"].as_u64();
                let mut pos_count = 0u64;
                if let Some(pi) = pos_idx {
                    if let Some(acc) = accessors.get(pi as usize) {
                        pos_count = acc["count"].as_u64().unwrap_or(0);
                        s.vertices += pos_count;
                        if let (Some(mn), Some(mx)) = (acc["min"].as_array(), acc["max"].as_array()) {
                            if mn.len() >= 3 && mx.len() >= 3 {
                                for k in 0..3 {
                                    if let (Some(a), Some(b)) = (mn[k].as_f64(), mx[k].as_f64()) {
                                        bmin[k] = bmin[k].min(a);
                                        bmax[k] = bmax[k].max(b);
                                        has_bbox = true;
                                    }
                                }
                            }
                        }
                    }
                }
                if attrs.get("NORMAL").is_some() {
                    s.has_normals = true;
                }
                if attrs.get("TEXCOORD_0").is_some() {
                    s.has_uv = true;
                }
                if attrs.get("COLOR_0").is_some() {
                    s.has_colors = true;
                }
                let mode = p["mode"].as_u64().unwrap_or(4);
                if let Some(ii) = p["indices"].as_u64() {
                    let icount = accessors
                        .get(ii as usize)
                        .and_then(|a| a["count"].as_u64())
                        .unwrap_or(0);
                    if mode == 4 {
                        s.triangles += icount / 3;
                    }
                } else if mode == 4 {
                    s.triangles += pos_count / 3;
                }
            }
        }
    }
    if has_bbox {
        s.bbox_min = Some(bmin);
        s.bbox_max = Some(bmax);
        s.size = Some([bmax[0] - bmin[0], bmax[1] - bmin[1], bmax[2] - bmin[2]]);
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_garbage() {
        assert!(parse_glb(b"not a glb file at all....").is_err());
        assert!(parse_glb(&[]).is_err());
    }
}