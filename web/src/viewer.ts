// Three.js 3D 预览器：按模型版本加载 GLB/glTF/STL，自动适配相机，支持版本切换缓存。

import * as THREE from 'three';
import { OrbitControls } from 'three/addons/controls/OrbitControls.js';
import { GLTFLoader } from 'three/addons/loaders/GLTFLoader.js';
import { STLLoader } from 'three/addons/loaders/STLLoader.js';
import type { ModelVersion } from './api';

const gltfLoader = new GLTFLoader();
const stlLoader = new STLLoader();

export class Viewer {
  readonly renderer: THREE.WebGLRenderer;
  readonly scene: THREE.Scene;
  readonly camera: THREE.PerspectiveCamera;
  readonly controls: OrbitControls;
  private holder: THREE.Group;
  private grid: THREE.GridHelper | null = null;
  private axes: THREE.AxesHelper | null = null;
  private cache = new Map<string, THREE.Object3D>();
  private curId = '';
  private curToken = 0;
  private container: HTMLElement;

  constructor(canvas: HTMLCanvasElement, container: HTMLElement) {
    this.container = container;
    this.renderer = new THREE.WebGLRenderer({
      canvas,
      antialias: true,
      alpha: true,
      preserveDrawingBuffer: true, // 截图用
    });
    this.renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
    this.renderer.setClearColor(0x0b0f14, 1);
    this.renderer.toneMapping = THREE.ACESFilmicToneMapping;
    this.renderer.toneMappingExposure = 1.05;

    this.scene = new THREE.Scene();
    this.scene.fog = new THREE.Fog(0x0b0f14, 40, 160);

    this.camera = new THREE.PerspectiveCamera(42, 1, 0.01, 2000);
    this.camera.position.set(3.2, 2.4, 4.2);

    this.controls = new OrbitControls(this.camera, canvas);
    this.controls.enableDamping = true;
    this.controls.dampingFactor = 0.08;
    this.controls.autoRotateSpeed = 1.6;

    // 灯光：半球 + 主光 + 补光 + 轮廓光
    const hemi = new THREE.HemisphereLight(0xdfefff, 0x1a2430, 1.15);
    this.scene.add(hemi);
    const key = new THREE.DirectionalLight(0xffffff, 2.1);
    key.position.set(4, 6, 5);
    this.scene.add(key);
    const fill = new THREE.DirectionalLight(0x9fc6ff, 0.7);
    fill.position.set(-5, 2, -3);
    this.scene.add(fill);
    const rim = new THREE.DirectionalLight(0x7fe0ff, 0.55);
    rim.position.set(-2, -4, 4);
    this.scene.add(rim);

    this.holder = new THREE.Group();
    this.scene.add(this.holder);
    this.scene.add(new THREE.AmbientLight(0x404a55, 0.6));

    new ResizeObserver(() => this.resize()).observe(container);
    this.resize();

    const tick = () => {
      requestAnimationFrame(tick);
      this.controls.update();
      this.renderer.render(this.scene, this.camera);
    };
    tick();
  }

  resize() {
    const w = Math.max(64, this.container.clientWidth);
    const h = Math.max(64, this.container.clientHeight);
    this.renderer.setSize(w, h, false);
    this.camera.aspect = w / h;
    this.camera.updateProjectionMatrix();
  }

  setAutoRotate(on: boolean) {
    this.controls.autoRotate = on;
  }

  get currentId(): string {
    return this.curId;
  }

  clear() {
    this.curToken += 1;
    this.curId = '';
    this.disposeHolder();
  }

  private disposeHolder() {
    this.holder.clear();
    if (this.grid) {
      this.scene.remove(this.grid);
      this.grid.geometry.dispose();
      (this.grid.material as THREE.Material).dispose();
      this.grid = null;
    }
    if (this.axes) {
      this.scene.remove(this.axes);
      this.axes = null;
    }
  }

  /** 返回 null 表示成功；返回字符串表示不支持/失败原因 */
  async show(format: string, id: string, url: string): Promise<string | null> {
    if (id === this.curId) return null;
    this.curId = id;
    const token = ++this.curToken;

    let obj = this.cache.get(id) ?? null;
    if (!obj) {
      try {
        obj = await this.loadObject(format, url);
      } catch (e: any) {
        if (token === this.curToken) {
          this.curId = '';
          this.disposeHolder();
        }
        return `加载失败：${e?.message ?? e}`;
      }
      this.cache.set(id, obj);
      if (this.cache.size > 32) {
        const firstKey = this.cache.keys().next().value as string | undefined;
        if (firstKey) this.cache.delete(firstKey);
      }
    }
    if (token !== this.curToken) return null; // 期间切了别的版本

    this.disposeHolder();
    const clone = obj.clone(true);
    this.holder.add(clone);
    this.fitAndDecorate(clone);
    return null;
  }

  private async loadObject(format: string, url: string): Promise<THREE.Object3D> {
    const f = format.toLowerCase();
    if (f === 'glb' || f === 'gltf') {
      const gltf = await gltfLoader.loadAsync(url);
      const root = gltf.scene || gltf.scenes[0];
      if (!root) throw new Error('GLTF 中没有场景');
      root.traverse((o: any) => {
        if (o.isMesh) {
          const mats: THREE.Material[] = Array.isArray(o.material) ? o.material : [o.material];
          for (const m of mats) {
            if (m) {
              const anyM = m as any;
              if (anyM.color && !anyM.map) {
                // 保持原色，但稍微提亮默认灰
                if (anyM.color.equals(new THREE.Color(1, 1, 1))) anyM.color.set(0xc9d6e2);
              }
              m.side = THREE.DoubleSide;
            }
          }
        }
      });
      return root;
    }
    if (f === 'stl') {
      const geo = await stlLoader.loadAsync(url);
      geo.computeVertexNormals();
      const mat = new THREE.MeshStandardMaterial({
        color: 0xb9c8d8,
        metalness: 0.15,
        roughness: 0.55,
        side: THREE.DoubleSide,
      });
      return new THREE.Mesh(geo, mat);
    }
    throw new Error(`格式 ${format} 暂不支持 3D 预览（已存档，可下载）`);
  }

  private fitAndDecorate(obj: THREE.Object3D) {
    this.holder.updateMatrixWorld(true);
    const box = new THREE.Box3().setFromObject(obj);
    if (!box.isEmpty() && Number.isFinite(box.min.x)) {
      const size = box.getSize(new THREE.Vector3());
      const center = box.getCenter(new THREE.Vector3());
      const radius = Math.max(size.length() * 0.5, 0.05);
      const fov = (this.camera.fov * Math.PI) / 180;
      const dist = (radius / Math.sin(fov / 2)) * 1.25;
      const dir = new THREE.Vector3(1, 0.72, 1.25).normalize();
      this.camera.position.copy(center).addScaledVector(dir, dist);
      this.camera.near = Math.max(0.001, dist / 500);
      this.camera.far = dist * 50 + 100;
      this.camera.updateProjectionMatrix();
      this.controls.target.copy(center);
      this.controls.update();

      // 地面网格
      const gsize = Math.max(1, Math.ceil((radius * 6) / Math.pow(10, Math.floor(Math.log10(radius * 6))) )) * Math.pow(10, Math.floor(Math.log10(radius * 6)));
      const grid = new THREE.GridHelper(gsize, 20, 0x2c4359, 0x1a2733);
      grid.position.set(center.x, box.min.y - radius * 0.01, center.z);
      (grid.material as THREE.Material).transparent = true;
      (grid.material as THREE.Material).opacity = 0.55;
      this.scene.add(grid);
      this.grid = grid;

      const axes = new THREE.AxesHelper(radius * 0.9);
      axes.position.set(box.min.x, box.min.y, box.min.z);
      this.scene.add(axes);
      this.axes = axes;
    } else {
      // 空模型：给个默认视角 + 网格
      this.camera.position.set(3.2, 2.4, 4.2);
      this.controls.target.set(0, 0, 0);
      this.controls.update();
      const grid = new THREE.GridHelper(8, 20, 0x2c4359, 0x1a2733);
      this.scene.add(grid);
      this.grid = grid;
    }
  }

  resetView() {
    if (this.holder.children.length > 0) {
      this.fitAndDecorate(this.holder.children[0]);
    }
  }

  snapshot(): string {
    this.renderer.render(this.scene, this.camera);
    return this.renderer.domElement.toDataURL('image/png');
  }
}

/** 模型版本对应的 3D 资源地址 */
export function modelUrl(m: ModelVersion): string {
  return `/api/models/${encodeURIComponent(m.id)}/glb`;
}