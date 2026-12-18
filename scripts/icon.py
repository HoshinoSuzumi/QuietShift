# Convert the original vector mark to the native multi-resolution resource.
from pathlib import Path
from io import BytesIO
import resvg_py
from PIL import Image
base = Path(__file__).resolve().parent.parent
out = base / 'assets'
out.mkdir(exist_ok=True)
img = Image.open(BytesIO(resvg_py.svg_to_bytes(svg_path=str(base / 'lab/design/logo.svg'),width=256,height=256)))
img.save(out / 'app.ico', sizes=[(v,v) for v in (16,20,24,32,40,48,64,128,256)])
