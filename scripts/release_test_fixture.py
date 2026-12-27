"""Load fresh script globals under each test's platform and environment overrides."""
import importlib.util
from pathlib import Path


def load_script(filename):
    path = Path(__file__).with_name(filename)
    spec = importlib.util.spec_from_file_location(path.stem.replace('-', '_'), path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module