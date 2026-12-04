"""Generate a deterministic synthetic file tree for differential testing.

Usage:
    python3 -I tools/oracle/gen_corpus.py <out_dir> [--entries N] [--seed S]

Names mix English words, camelCase, separators (`_ - . space`), versions,
dates and Chinese words so that keyword, fuzzy and pinyin ranking can be
compared between the reference engine and ours. Files are empty. The tree
is recreated from scratch on every run.
"""

import argparse
import os
import random
import shutil

WORDS = (
    "alpha beta gamma delta report annual budget invoice notes draft final "
    "project source build config setup readme license change log test spec "
    "design meeting minutes summary data export import backup archive photo "
    "image video music audio track album cover resume letter contract plan "
    "visual studio code python rust java node module package server client "
    "database schema query index search engine launcher window explorer shell "
    "listary everything total commander directory opus file dialog quick switch"
).split()

CN_WORDS = (
    "报告 年度 预算 发票 笔记 草稿 项目 源码 配置 说明 测试 设计 会议 纪要 "
    "数据 导出 备份 归档 照片 图片 视频 音乐 简历 合同 计划 中国 北京 上海 "
    "工作 学习 资料 文档 下载 桌面 新建 文件夹 重要 临时 银行 长城 行政 音乐会"
).split()

EXTS = "txt md docx xlsx pptx pdf png jpg mp3 mp4 zip rs py js ts json toml exe lnk log csv".split()


def camel(words):
    return words[0] + "".join(w.capitalize() for w in words[1:])


def make_name(rng):
    kind = rng.random()
    n = rng.randint(1, 4)
    if kind < 0.20:
        base = camel(rng.sample(WORDS, n))
    elif kind < 0.40:
        base = rng.choice(["_", "-", ".", " "]).join(rng.sample(WORDS, n))
    elif kind < 0.55:
        base = " ".join(w.capitalize() for w in rng.sample(WORDS, n))
    elif kind < 0.75:
        base = "".join(rng.sample(CN_WORDS, rng.randint(1, 3)))
    elif kind < 0.85:
        base = rng.choice(CN_WORDS) + rng.choice(["_", " ", "-", ""]) + rng.choice(WORDS)
    else:
        base = rng.choice(WORDS) + rng.choice(["", "_", "-", " "]) + str(rng.randint(1, 2025))
    if rng.random() < 0.2:
        base += f" v{rng.randint(1, 9)}.{rng.randint(0, 20)}"
    return base


def generate(out_dir, entries, seed):
    rng = random.Random(seed)
    if os.path.exists(out_dir):
        shutil.rmtree(out_dir)
    os.makedirs(out_dir)
    dirs = [out_dir]
    made = 0
    while made < entries:
        parent = rng.choice(dirs[-200:] if rng.random() < 0.7 else dirs)
        if rng.random() < 0.15 and len(dirs) < entries // 8:
            path = os.path.join(parent, make_name(rng))
            if not os.path.exists(path):
                os.mkdir(path)
                dirs.append(path)
                made += 1
        else:
            path = os.path.join(parent, f"{make_name(rng)}.{rng.choice(EXTS)}")
            if not os.path.exists(path):
                open(path, "w").close()
                made += 1
    return made, len(dirs) - 1


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("out_dir")
    ap.add_argument("--entries", type=int, default=8000)
    ap.add_argument("--seed", type=int, default=20261204)
    a = ap.parse_args()
    made, dirs = generate(a.out_dir, a.entries, a.seed)
    print(f"{made} entries ({dirs} folders) under {a.out_dir}")


if __name__ == "__main__":
    main()
