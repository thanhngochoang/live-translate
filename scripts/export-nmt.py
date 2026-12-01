#!/usr/bin/env bash
""":"
# Self-bootstrapping launcher: runs this script inside build/nmt-venv (Python 3.12: torch has no wheels for newer).
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VENV="$ROOT/build/nmt-venv"
PY="$VENV/bin/python3"

if [ ! -f "$PY" ]; then
    echo "Creating virtual environment at $VENV..."
    if command -v uv >/dev/null 2>&1; then
        uv venv -p 3.12 "$VENV"
        VIRTUAL_ENV="$VENV" uv pip install -r "$ROOT/scripts/nmt-requirements.txt"
    else
        python3.12 -m venv "$VENV"
        "$VENV/bin/pip" install --upgrade pip
        "$VENV/bin/pip" install -r "$ROOT/scripts/nmt-requirements.txt"
    fi
fi

exec "$PY" "$0" "$@"
"""
"""
Builds the two translation models the Android app downloads, into build/models/nmt/:

- opus-zh-vi: Helsinki-NLP/opus-mt-zh-vi -> ONNX -> int8 (dynamic, per channel, every supported op) ~146 MB.
  Same quality as fp32 on FLORES-200 zh->vi (chrF++ 30.1 vs 29.8) at a quarter of the size.
- nllb-600m: facebook/nllb-200-distilled-600M with its 256k vocabulary cut to the ~36.5k pieces English and
  Vietnamese use (pieces seen in OPUS-100 en-vi + FLORES dev, every Latin/Vietnamese single character, the special
  and the eng_Latn/vie_Latn tokens) -> ONNX -> int8 ~481 MB (was 1157 MB). kept_ids.txt lists the original
  Hugging Face id of each model id; the app's NllbTokenizer maps through it.

Then writes meta.json files, the tokenizer/translation goldens and runs a quality check on FLORES devtest.
Usage: scripts/export-nmt.py   (needs network for Hugging Face, OPUS-100 and FLORES on the first run)
"""
import io
import json
import pickle
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unicodedata
import urllib.request
from pathlib import Path

try:  # Behind TLS-inspecting proxies, trust the OS certificate store.
    import truststore
    truststore.inject_into_ssl()
except ImportError:
    pass

ROOT = Path(__file__).resolve().parent.parent
ASSETS_DIR = ROOT / "build" / "models"
NLLB_DIR = ASSETS_DIR / "nmt" / "nllb-600m"
OPUS_DIR = ASSETS_DIR / "nmt" / "opus-zh-vi"
WORK = ROOT / "build" / "nmt-work"
TEST_RES_DIR = ROOT / "app" / "src" / "test" / "resources" / "nmt"
ANDR_ASSETS_DIR = ROOT / "app" / "src" / "androidTest" / "assets" / "nmt"
NLLB_HF = "facebook/nllb-200-distilled-600M"
OPUS_HF = "Helsinki-NLP/opus-mt-zh-vi"

# Suite lines from spike
SUITE_EN = [
    ("en01", "It runs in under two hundred milliseconds."),
    ("en02", "I didn't mean to hurt you, but you left me no choice."),
    ("en03", "The board approved the merger yesterday despite the shareholders' objections."),
    ("en04", "So what we're gonna do is take this one and put it over there."),
    ("en05", "He was supposed to call me back an hour ago and I still haven't heard anything from him, which is really starting to worry me."),
    ("en06", "Don't beat around the bush, just tell me what happened."),
    ("en07", "You're telling me you drove all the way here just to return my umbrella?"),
    ("en08", "If you don't subscribe, you'll miss next week's episode."),
    ("en09", "My social battery runs out really quickly."),
    ("en10", "Honestly, I'm not even mad, I'm just disappointed."),
]

SUITE_ZH = [
    ("zh01", "大人，属下有一事相求。"),
    ("zh02", "你今天吃饭了吗？"),
    ("zh03", "这个项目的进度比我们预期的要慢很多。"),
    ("zh04", "我真的不知道该怎么办了。"),
    ("zh05", "我觉得这件事情我们应该再考虑一下，不要急着做决定。"),
    ("zh06", "陛下，草民不敢。"),
    ("zh07", "来人，把他给我拿下！"),
    ("zh08", "你别以为我不知道你在背后搞什么鬼。"),
    ("zh09", "这家店的火锅特别好吃，下次带你来。"),
    ("zh10", "师父，弟子知错了。"),
]

EDGE_EN = [
    "",
    "   ",
    "OK.",
    "I'm 25 years old — no, 26!",
    "3.5 km/h",
    "COVID-19",
    "e-mail me @ 9:30am",
    "naïve café",
    "Wait... what?!",
    "😀 lol",
]

EDGE_ZH = [
    "我们明天开meeting",
    "１２３",
    "２０２６年１１月９日",
    "你好！！",
    "“引号”",
    "（括号）",
    "一、二、三",
    "😀哈哈",
]

REVIEW_FOCUS_LINES = [
    ("rf02_long_en", "EN", "he was supposed to call me back an hour ago and I still haven't heard anything from him which is really starting to worry me because usually he always checks in when he arrives at the hotel especially after such a long and exhausting flight across the country"),
    ("rf05_mixed_zh", "ZH", "我们明天开meeting"),
    ("rf05_mixed_en", "EN", "let's go to the 公司 now"),
    ("rf02_long_zh", "ZH", "他本来应该在一个小时前给我回电话的但是我到现在都还没有收到他的任何消息这真的让我开始感到非常担心了因为平时他到了酒店之后总是会第一时间联系我特别是在经历了这么长时间的跨国飞行之后"),
    ("rf05_mixed_zh2", "ZH", "这个项目的budget还没有approve"),
]


# Quality floors (chrF++ on FLORES devtest[:200], beam 4), measured 2026-11-30 with Python ORT 1.32: NLLB trimmed int8
# 57.25, OPUS int8 30.09. On the Android ORT 1.28.2 runtime (emulator) OPUS int8 scored 29.40 and fp32 29.75: int8 results
# vary by runtime and CPU, so the device tests (NmtEngineGoldenTest) compare by chrF, not exact text.
NLLB_CHRF_FLOOR = 56.5
OPUS_CHRF_FLOOR = 29.5

def check_size(model_name: str, model_dir: Path, max_bytes: int):
    onnx_files = list(model_dir.glob("*.onnx"))
    if list(model_dir.glob("*.onnx_data")):
        raise ValueError(f"Found sibling .onnx_data files in {model_dir}")
    total = sum(f.stat().st_size for f in onnx_files)
    print(f"[{model_name}] Total ONNX size: {total / 1e6:.1f} MB (max {max_bytes / 1e6:.1f} MB)")
    if total > max_bytes:
        raise ValueError(f"[{model_name}] Exceeds size limit: {total} > {max_bytes}")


def export_onnx(model: str, out: Path):
    """Exports a local Hugging Face model directory (never a hub id: the CLI runs without the trust store)."""
    subprocess.run([str(Path(sys.executable).parent / "optimum-cli"), "export", "onnx", "--model", model,
                    "--task", "text2text-generation-with-past", "--no-post-process", str(out)], check=True)


def quantize_and_merge(src: Path, dst: Path):
    """int8 dynamic quantization (per channel, all supported ops incl. Gather), then merge the two decoders."""
    from onnxruntime.quantization import QuantType, quantize_dynamic
    from optimum.onnx import merge_decoders
    kw = dict(weight_type=QuantType.QInt8, per_channel=True, extra_options={"EnableSubgraph": True})
    quantize_dynamic(src / "encoder_model.onnx", dst / "encoder_model.onnx", **kw)
    quantize_dynamic(src / "decoder_model.onnx", src / "decoder_int8.onnx", **kw)
    quantize_dynamic(src / "decoder_with_past_model.onnx", src / "decoder_with_past_int8.onnx", **kw)
    merge_decoders(decoder=src / "decoder_int8.onnx", decoder_with_past=src / "decoder_with_past_int8.onnx",
                   save_path=dst / "decoder_model_merged.onnx", strict=False)


def past_input_names(decoder: Path):
    import onnx
    m = onnx.load(str(decoder), load_external_data=False)
    return [i.name for i in m.graph.input if i.name.startswith("past_key_values.")]


def export_opus():
    print("\n=== OPUS-MT zh-vi: export + int8 ===")
    OPUS_DIR.mkdir(parents=True, exist_ok=True)
    from huggingface_hub import snapshot_download
    # Download in this process (TLS trust store above), then export from the local copy.
    src = snapshot_download(OPUS_HF, allow_patterns=["*.json", "*.spm", "pytorch_model.bin", "*.txt"])
    with tempfile.TemporaryDirectory() as tmp:
        tmp_p = Path(tmp)
        export_onnx(src, tmp_p)
        quantize_and_merge(tmp_p, OPUS_DIR)
        for f in ("source.spm", "target.spm", "vocab.json", "config.json", "generation_config.json", "tokenizer_config.json"):
            shutil.copy(tmp_p / f, OPUS_DIR / f)
    check_size("OPUS", OPUS_DIR, 200 * 1000 * 1000)
    meta = {
        "model": "opus-zh-vi", "eos": 0, "pad": 65000, "unk": 1, "decoderStart": 65000,
        "forcedBos": None, "srcLangToken": None, "badWords": [[65000]], "forcedEosAtMax": True,
        "lengthPenalty": 1.0, "earlyStopping": True, "numLayers": 6, "numHeads": 8, "headDim": 64,
        "pastInputNames": past_input_names(OPUS_DIR / "decoder_model_merged.onnx"),
    }
    (OPUS_DIR / "meta.json").write_text(json.dumps(meta, indent=2, ensure_ascii=False), encoding="utf-8")
    print("Wrote OPUS meta.json")


# ---- NLLB vocabulary trimming -------------------------------------------------------------------------------

def hf_id(sp_index: int) -> int:
    """SentencePiece index -> Hugging Face/fairseq id (same offset as NllbTokenizer.kt)."""
    return {0: 3, 1: 0, 2: 2}.get(sp_index, sp_index + 1)


def latin_or_vietnamese(ch: str) -> bool:
    o = ord(ch)
    return (o < 0x250 or 0x1E00 <= o <= 0x1EFF or 0x2000 <= o <= 0x206F or 0x20A0 <= o <= 0x20CF
            or 0x300 <= o <= 0x36F or 0x2100 <= o <= 0x214F or 0x2190 <= o <= 0x21FF or 0x2200 <= o <= 0x22FF)


def flores_lines(split: str, lang: str):
    cache = WORK / f"flores.{split}.{lang}"
    if not cache.exists():
        WORK.mkdir(parents=True, exist_ok=True)
        req = urllib.request.Request("https://dl.fbaipublicfiles.com/nllb/flores200_dataset.tar.gz",
                                     headers={"User-Agent": "VoiceTrans/1.0"})
        with urllib.request.urlopen(req) as resp, tarfile.open(fileobj=io.BytesIO(resp.read()), mode="r:gz") as tar:
            for m in tar.getmembers():
                for sp_ in ("dev", "devtest"):
                    for lg in ("eng_Latn", "zho_Hans", "vie_Latn"):
                        if m.name.endswith(f"{sp_}/{lg}.{sp_}"):
                            (WORK / f"flores.{sp_}.{lg}").write_bytes(tar.extractfile(m).read())
    return [l.rstrip("\n") for l in cache.read_text(encoding="utf-8").splitlines()]


def nllb_kept_ids(sp, tok) -> list:
    """Original HF ids to keep: pieces English/Vietnamese text uses, plus single Latin characters as a fallback."""
    from datasets import load_dataset
    counts = set()
    ds = load_dataset("Helsinki-NLP/opus-100", "en-vi", split="train")
    texts = [t for r in ds["translation"] for t in (r["en"], r["vi"])]
    texts += flores_lines("dev", "eng_Latn") + flores_lines("dev", "vie_Latn")
    for i in range(0, len(texts), 20000):
        batch = [unicodedata.normalize("NFKC", t.strip()) for t in texts[i:i + 20000]]
        for ids in sp.encode(batch):
            counts.update(ids)
    keep = {0, 1, 2, 3} | {hf_id(i) for i in counts}
    for i in range(sp.get_piece_size()):
        p = sp.id_to_piece(i).replace("▁", "")
        if p == "" or (len(p) == 1 and latin_or_vietnamese(p)):
            keep.add(hf_id(i))
    keep |= {tok.convert_tokens_to_ids("eng_Latn"), tok.convert_tokens_to_ids("vie_Latn")}
    return sorted(keep)


def export_nllb():
    print("\n=== NLLB-600M: trim vocabulary to EN+VI, export + int8 ===")
    import sentencepiece as spm
    import torch
    from huggingface_hub import snapshot_download
    from transformers import AutoModelForSeq2SeqLM, AutoTokenizer

    NLLB_DIR.mkdir(parents=True, exist_ok=True)
    snap = Path(snapshot_download(NLLB_HF, allow_patterns=["*.json", "*.model", "pytorch_model.bin"]))
    tok = AutoTokenizer.from_pretrained(str(snap))
    sp = spm.SentencePieceProcessor(model_file=str(snap / "sentencepiece.bpe.model"))
    keep = nllb_kept_ids(sp, tok)
    assert keep[:4] == [0, 1, 2, 3]
    remap = {old: i for i, old in enumerate(keep)}
    print(f"Keeping {len(keep)} of {len(tok)} vocabulary entries")

    model = AutoModelForSeq2SeqLM.from_pretrained(str(snap), dtype=torch.float32)
    W = model.model.shared.weight.data
    emb = torch.nn.Embedding(len(keep), W.shape[1], padding_idx=model.config.pad_token_id)
    emb.weight.data = W[torch.tensor(keep)].clone()
    model.model.shared = emb
    model.model.encoder.embed_tokens.weight = emb.weight
    model.model.decoder.embed_tokens.weight = emb.weight
    model.lm_head = torch.nn.Linear(W.shape[1], len(keep), bias=False)
    model.lm_head.weight = emb.weight
    model.config.vocab_size = len(keep)
    gc = model.generation_config
    gc.decoder_start_token_id, gc.eos_token_id, gc.pad_token_id, gc.bos_token_id = 2, 2, 1, 0
    gc.forced_bos_token_id = remap[tok.convert_tokens_to_ids("vie_Latn")]

    with tempfile.TemporaryDirectory() as tmp:
        tmp_p = Path(tmp)
        trimmed = tmp_p / "hf"
        model.save_pretrained(str(trimmed))
        del model
        export_onnx(str(trimmed), tmp_p / "onnx")
        quantize_and_merge(tmp_p / "onnx", NLLB_DIR)
        for f in ("config.json", "generation_config.json"):
            shutil.copy(trimmed / f, NLLB_DIR / f)
    shutil.copy(snap / "sentencepiece.bpe.model", NLLB_DIR / "sentencepiece.bpe.model")
    (NLLB_DIR / "kept_ids.txt").write_text("\n".join(map(str, keep)) + "\n", encoding="utf-8")
    check_size("NLLB", NLLB_DIR, 520 * 1000 * 1000)

    meta = {
        "model": "nllb-600m", "eos": 2, "pad": 1, "unk": 3, "decoderStart": 2,
        "forcedBos": remap[tok.convert_tokens_to_ids("vie_Latn")],
        "srcLangToken": remap[tok.convert_tokens_to_ids("eng_Latn")],
        "badWords": [], "forcedEosAtMax": False, "lengthPenalty": 1.0, "earlyStopping": True,
        "numLayers": 12, "numHeads": 16, "headDim": 64,
        "pastInputNames": past_input_names(NLLB_DIR / "decoder_model_merged.onnx"),
    }
    (NLLB_DIR / "meta.json").write_text(json.dumps(meta, indent=2, ensure_ascii=False), encoding="utf-8")
    print("Wrote NLLB meta.json and kept_ids.txt")


class TrimmedNllb:
    """Python twin of NllbTokenizer.kt with kept_ids.txt: full SentencePiece encode, then map ids; pieces outside
    the kept vocabulary split greedily into the longest kept pieces."""

    def __init__(self):
        from transformers import AutoTokenizer
        from huggingface_hub import snapshot_download
        snap = Path(snapshot_download(NLLB_HF, allow_patterns=["*.json", "*.model"]))
        self.tok = AutoTokenizer.from_pretrained(str(snap), src_lang="eng_Latn")
        self.kept = [int(x) for x in (NLLB_DIR / "kept_ids.txt").read_text().split()]
        self.old2new = {o: i for i, o in enumerate(self.kept)}
        self.pieces = {self.tok.convert_ids_to_tokens(o): i for i, o in enumerate(self.kept) if 3 < o < 256000}
        self.maxlen = max(len(p) for p in self.pieces)
        meta = json.loads((NLLB_DIR / "meta.json").read_text())
        self.vie, self.eng = meta["forcedBos"], meta["srcLangToken"]

    def _split(self, piece):
        out, i = [], 0
        while i < len(piece):
            for j in range(min(len(piece), i + self.maxlen), i, -1):
                if piece[i:j] in self.pieces:
                    out.append(self.pieces[piece[i:j]]); i = j; break
            else:
                out.append(3); i += 1
        return out

    def encode(self, text):
        ids = []
        for o in self.tok(text)["input_ids"]:
            ids += [self.old2new[o]] if o in self.old2new else self._split(self.tok.convert_ids_to_tokens(o))
        return ids

    def decode(self, ids):
        return self.tok.decode([self.kept[i] for i in ids], skip_special_tokens=True).strip()


def generate_goldens(flores_eng, flores_zh):
    print("\n=== Generating Goldens ===")
    import torch
    from transformers import AutoTokenizer
    from optimum.onnxruntime import ORTModelForSeq2SeqLM
    TEST_RES_DIR.mkdir(parents=True, exist_ok=True)
    ANDR_ASSETS_DIR.mkdir(parents=True, exist_ok=True)

    nllb = TrimmedNllb()
    tok_opus = AutoTokenizer.from_pretrained(str(OPUS_DIR))
    model_nllb = ORTModelForSeq2SeqLM.from_pretrained(str(NLLB_DIR), use_cache=True, use_merged=True)
    model_opus = ORTModelForSeq2SeqLM.from_pretrained(str(OPUS_DIR), use_cache=True, use_merged=True)

    cases = [(cid, "EN", t) for cid, t in SUITE_EN] + [(cid, "ZH", t) for cid, t in SUITE_ZH] + REVIEW_FOCUS_LINES
    translations = []
    for cid, lang, text in cases:
        if lang == "EN":
            x = torch.tensor([nllb.encode(text)])
            kw = dict(input_ids=x, attention_mask=torch.ones_like(x), forced_bos_token_id=nllb.vie)
            out_final = model_nllb.generate(**kw, num_beams=4, max_new_tokens=128)
            out_draft = model_nllb.generate(**kw, num_beams=1, max_new_tokens=64)
            final_str, draft_str = nllb.decode(out_final[0].tolist()), nllb.decode(out_draft[0].tolist())
        else:
            enc = tok_opus(text, return_tensors="pt")
            out_final = model_opus.generate(**enc, num_beams=4, max_new_tokens=128)
            out_draft = model_opus.generate(**enc, num_beams=1, max_new_tokens=64)
            final_str = tok_opus.decode(out_final[0], skip_special_tokens=True).strip()
            draft_str = tok_opus.decode(out_draft[0], skip_special_tokens=True).strip()
        translations.append({"id": cid, "lang": lang, "text": text, "final": final_str, "draft": draft_str,
                             "_final_ids": out_final[0].tolist()})
        print(f"[{cid}] FINAL: {final_str} | DRAFT: {draft_str}")

    clean = [{k: v for k, v in t.items() if not k.startswith("_")} for t in translations]
    (ANDR_ASSETS_DIR / "translations.json").write_text(json.dumps(clean, indent=2, ensure_ascii=False), encoding="utf-8")

    corpus_en = [t for _, t in SUITE_EN] + EDGE_EN + flores_eng
    nllb_gold = {
        "encode": [{"text": t, "ids": nllb.encode(t)} for t in corpus_en],
        "decode": [{"ids": t["_final_ids"], "text": t["final"]} for t in translations if t["lang"] == "EN"],
    }
    (TEST_RES_DIR / "tokenizer-nllb-600m.json").write_text(json.dumps(nllb_gold, indent=2, ensure_ascii=False), encoding="utf-8")

    corpus_zh = [t for _, t in SUITE_ZH] + EDGE_ZH + flores_zh
    opus_gold = {
        "encode": [{"text": t, "ids": tok_opus(t)["input_ids"]} for t in corpus_zh],
        "decode": [{"ids": t["_final_ids"], "text": t["final"]} for t in translations if t["lang"] == "ZH"],
    }
    (TEST_RES_DIR / "tokenizer-opus-zh-vi.json").write_text(json.dumps(opus_gold, indent=2, ensure_ascii=False), encoding="utf-8")
    print("Wrote translations.json and tokenizer goldens")


def quality_check(n=200):
    """chrF++ against the FLORES-200 devtest references; fails below the floors measured for this recipe."""
    print(f"\n=== Quality check: FLORES-200 devtest, first {n} lines, beam 4 ===")
    import sacrebleu
    import torch
    from transformers import AutoTokenizer
    from optimum.onnxruntime import ORTModelForSeq2SeqLM
    ref = flores_lines("devtest", "vie_Latn")[:n]

    nllb = TrimmedNllb()
    m = ORTModelForSeq2SeqLM.from_pretrained(str(NLLB_DIR), use_cache=True, use_merged=True)
    hyp = []
    for t in flores_lines("devtest", "eng_Latn")[:n]:
        x = torch.tensor([nllb.encode(t)])
        y = m.generate(input_ids=x, attention_mask=torch.ones_like(x), forced_bos_token_id=nllb.vie, num_beams=4, max_new_tokens=128)
        hyp.append(nllb.decode(y[0].tolist()))
    en = sacrebleu.corpus_chrf(hyp, [ref], word_order=2).score

    tok = AutoTokenizer.from_pretrained(str(OPUS_DIR))
    m = ORTModelForSeq2SeqLM.from_pretrained(str(OPUS_DIR), use_cache=True, use_merged=True)
    hyp = []
    for t in flores_lines("devtest", "zho_Hans")[:n]:
        y = m.generate(**tok(t, return_tensors="pt"), num_beams=4, max_new_tokens=128)
        hyp.append(tok.decode(y[0], skip_special_tokens=True).strip())
    zh = sacrebleu.corpus_chrf(hyp, [ref], word_order=2).score
    print(f"chrF++ EN->VI (NLLB): {en:.2f}   ZH->VI (OPUS): {zh:.2f}")
    if en < NLLB_CHRF_FLOOR or zh < OPUS_CHRF_FLOOR:
        raise ValueError(f"Quality below floor (NLLB >= {NLLB_CHRF_FLOOR}, OPUS >= {OPUS_CHRF_FLOOR})")
    print("Quality check PASSED")


def main():
    export_opus()
    export_nllb()
    generate_goldens(flores_lines("dev", "eng_Latn")[:300], flores_lines("dev", "zho_Hans")[:300])
    quality_check()
    print("\n=== Model export and golden generation complete! ===")


if __name__ == "__main__":
    main()
