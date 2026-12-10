// SPDX-License-Identifier: GPL-2.0
/*
 * Samsung Galaxy A21s (SM-A217F, Exynos 850) V4L2 Camera Capture Driver.
 *
 * Exposes standard V4L2 capture device (/dev/video0) backed by Exynos 850
 * CSIS v5.3 + VCDMA v1.2 (POTF/PRL direct-to-DMA path) + Front HI1336
 * (1024x768 RAW10-in-16bit SGBRG10 @ ~30fps) with V4L2 exposure & gain
 * controls for closed-loop userspace AE.
 */
#include <linux/arm-smccc.h>
#include <linux/clk.h>
#include <linux/delay.h>
#include <linux/dma-mapping.h>
#include <linux/i2c.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/irqdomain.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/of.h>
#include <linux/of_irq.h>
#include <linux/platform_device.h>
#include <linux/regulator/s2mpb03.h>
#include <linux/spinlock.h>
#include <dt-bindings/clock/exynos850.h>
#include <media/v4l2-ctrls.h>
#include <media/v4l2-device.h>
#include <media/v4l2-ioctl.h>
#include <media/videobuf2-dma-contig.h>
#include <media/videobuf2-v4l2.h>

#include "hi1336_1024x768.h"

#define DRV_NAME		"a21s-cam"
#define FRAME_W			1024
#define FRAME_H			768
#define FRAME_BPL		(FRAME_W * 2)
#define FRAME_BYTES		(FRAME_BPL * FRAME_H)

#define SMC_CMD_PREPARE_PD_ONOFF	0x82000410UL
#define EXYNOS_WAKEUP_PD_DOWN		1UL
#define RUNTIME_PM_TZPC_GROUP		2UL
#define PD_IS_TZPC_ADDR			0x14510204UL

#define PMU_BASE		0x11860000
#define PMU_SIZE		0x4000
#define PMU_IS_CFG		0x2100
#define PMU_IS_STAT		0x2104
#define PMU_DPHY_ISO		0x0730

#define CMU_TOP_BASE		0x120e0000
#define CMU_TOP_SIZE		0x4000
#define PINCTRL_ALIVE_BASE	0x11850000
#define PINCTRL_PERI_BASE	0x139b0000
#define PINCTRL_SIZE		0x1000
#define GPA2_OFF		0x040
#define GPG2_OFF		0x0a0
#define GPC0_OFF		0x0e0

#define CSIS0_BASE		0x14400000
#define CSIS_SIZE		0x1000
#define DPHY0_BASE		0x14490000
#define DPHY_SIZE		0x4000
#define SYSREG_IS_BASE		0x14520000
#define SYSREG_IS_SIZE		0x1000
#define SYSREG_IS_GLUE_CON0	0x0428
#define SYSREG_IS_GLUE_CON4	0x0438
#define SYSREG_IS_PHY_RST_OFF	0x0500
#define SYSMMU_IS0_BASE		0x14550000

/* CSIS v5.3 core registers */
#define CSIS_R_CMN_CTRL		0x0004
#define CSIS_R_UPD_SDW		0x000c
#define CSIS_R_INT_MSK0		0x0010
#define CSIS_R_INT_SRC0		0x0014
#define CSIS_R_INT_MSK1		0x0018
#define CSIS_R_INT_SRC1		0x001c
#define CSIS_R_FS_INT_MSK	0x0020
#define CSIS_R_FS_INT_SRC	0x0024
#define CSIS_R_FE_INT_MSK	0x0028
#define CSIS_R_FE_INT_SRC	0x002c
#define CSIS_R_ISP_CONFIG_CH0	0x0040
#define CSIS_R_ISP_RESOL_CH0	0x0044
#define CSIS_R_PHY_CMN_CTRL	0x0704

/* CSIS VCDMA v1.2 registers */
#define CSIS_DMA_CMN_BASE	0x14430000
#define CSIS_DMA0_VC0_BASE	0x14431000
#define CSIS_DMA0_CMN_BASE	0x14431400
#define CSIS_DMA_R_ARB_PRI	0x0000
#define CSIS_DMA_R_COMMON_CTRL	0x0008
#define CSIS_DMA_R_SRAM_SPLIT	0x000c
#define CSIS_DMA_R_MATRIX	0x0010
#define CSIS_DMA_R_CLK_CTRL	0x0014
#define CSIS_DMA_R_MAX_MO	0x0018
#define CSIS_R_DMA0_CTRL	0x0000
#define CSIS_R_DMA0_FMT		0x0004
#define CSIS_R_DMA0_ADDR1	0x0010
#define CSIS_R_DMA0_ACT_CTRL	0x0030
#define CSIS_R_DMA0_RESOL	0x0040
#define CSIS_R_DMA0_FCNTSEQ	0x0050
#define CSIS_R_DMA_DATA_CTRL	0x0000
#define CSIS_R_DMA_INT_MASK	0x0004
#define CSIS_R_DMA_INT_SRC	0x0008
#define CSIS_R_DMA_OTF_FMT	0x001c

#define DMA0_GIC_SPI		144 /* 0x90 in exynos3830.dts */

struct a21s_cam_buf {
	struct vb2_v4l2_buffer vb;
	struct list_head list;
	dma_addr_t dma_addr;
};

struct a21s_cam {
	struct platform_device *pdev;
	struct v4l2_device v4l2_dev;
	struct video_device vdev;
	struct vb2_queue queue;
	struct v4l2_ctrl_handler ctrl_hdl;
	struct mutex lock;

	void __iomem *pmu;
	void __iomem *cmu_top;
	void __iomem *p_alive;
	void __iomem *p_peri;
	void __iomem *csis0;
	void __iomem *dphy0;
	void __iomem *sysreg;
	void __iomem *sysmmu0;
	void __iomem *dma_top;
	void __iomem *dma_vc0;
	void __iomem *dma_cmn;

	struct i2c_adapter *a_pmic;
	struct i2c_adapter *a_hsi0;
	struct clk *clks[12];
	int n_clks;
	int dma_irq;

	void *scratch_cpu;
	dma_addr_t scratch_dma;

	spinlock_t buf_lock;
	struct list_head queued_bufs;
	struct a21s_cam_buf *active_buf;
	u32 sequence;
	bool streaming;

	s32 exposure;
	s32 again;
};

static void pin_set_func(void __iomem *base, u32 bank_off, u32 pin, u32 func)
{
	u32 con = readl(base + bank_off);

	con &= ~(0xfu << (pin * 4));
	con |= (func & 0xfu) << (pin * 4);
	writel(con, base + bank_off);
}

static void gpio_out(void __iomem *base, u32 bank_off, u32 pin, int val)
{
	u32 dat;

	pin_set_func(base, bank_off, pin, 1);
	dat = readl(base + bank_off + 0x4);
	if (val)
		dat |= BIT(pin);
	else
		dat &= ~BIT(pin);
	writel(dat, base + bank_off + 0x4);
}

static void mclk1_enable(struct a21s_cam *cam, bool on)
{
	u32 v;

	if (on) {
		v = readl(cam->cmu_top + 0x100c) & ~BIT(0);
		writel(v, cam->cmu_top + 0x100c);
		v = readl(cam->cmu_top + 0x1818) & ~0xfu;
		writel(v, cam->cmu_top + 0x1818);
		v = readl(cam->cmu_top + 0x2014) | BIT(21);
		writel(v, cam->cmu_top + 0x2014);
		pin_set_func(cam->p_peri, GPC0_OFF, 1, 2);
	} else {
		pin_set_func(cam->p_peri, GPC0_OFF, 1, 0);
		v = readl(cam->cmu_top + 0x2014) & ~BIT(21);
		writel(v, cam->cmu_top + 0x2014);
	}
}

static struct i2c_adapter *find_i2c(const char *compat, const char *substr)
{
	struct device_node *np;
	struct i2c_adapter *adap = NULL;

	for_each_compatible_node(np, NULL, compat) {
		if (strstr(np->full_name, substr)) {
			adap = of_find_i2c_adapter_by_node(np);
			of_node_put(np);
			return adap;
		}
	}
	return NULL;
}

static int s2mpb03_ldo(struct i2c_adapter *pmic, int ldo_num, bool on)
{
	u8 reg = S2MPB03_REG_LDO1_CTRL + (ldo_num - 1);
	u8 val = 0, wbuf[2];
	struct i2c_msg msgs[2] = {
		{ .addr = 0x56, .flags = 0, .len = 1, .buf = &reg },
		{ .addr = 0x56, .flags = I2C_M_RD, .len = 1, .buf = &val },
	};
	struct i2c_msg wmsg = { .addr = 0x56, .flags = 0, .len = 2, .buf = wbuf };

	if (i2c_transfer(pmic, msgs, 2) != 2)
		return -EIO;
	val = on ? (val | S2MPB03_LDO_ENABLE_MASK) : (val & ~S2MPB03_LDO_ENABLE_MASK);
	wbuf[0] = reg;
	wbuf[1] = val;
	return i2c_transfer(pmic, &wmsg, 1) == 1 ? 0 : -EIO;
}

static int hi1336_write16(struct i2c_adapter *adap, u16 reg, u16 val)
{
	u8 buf[4] = { reg >> 8, reg & 0xff, val >> 8, val & 0xff };
	struct i2c_msg msg = { .addr = 0x20, .flags = 0, .len = 4, .buf = buf };

	return i2c_transfer(adap, &msg, 1) == 1 ? 0 : -EIO;
}

static int hi1336_write8(struct i2c_adapter *adap, u16 reg, u8 val)
{
	u8 buf[3] = { reg >> 8, reg & 0xff, val };
	struct i2c_msg msg = { .addr = 0x20, .flags = 0, .len = 3, .buf = buf };

	return i2c_transfer(adap, &msg, 1) == 1 ? 0 : -EIO;
}

static int hi1336_write_table(struct i2c_adapter *adap, const u32 *tbl, size_t n)
{
	size_t i;
	int ret;

	for (i = 0; i + 2 < n; i += 3) {
		u32 reg = tbl[i], val = tbl[i + 1], width = tbl[i + 2];

		if (reg == 0xffff) {
			msleep(val);
			continue;
		}
		if (width == 2)
			ret = hi1336_write16(adap, (u16)reg, (u16)val);
		else
			ret = hi1336_write8(adap, (u16)reg, (u8)val);
		if (ret)
			return ret;
	}
	return 0;
}

static void a21s_cam_set_dma_addr(struct a21s_cam *cam, dma_addr_t addr)
{
	int i;

	for (i = 0; i < 4; i++)
		writel((u32)addr, cam->dma_vc0 + CSIS_R_DMA0_ADDR1 + i * 4);
}

static irqreturn_t a21s_cam_dma_isr(int irq, void *dev_id)
{
	struct a21s_cam *cam = dev_id;
	u32 status;
	unsigned long flags;

	status = readl(cam->dma_cmn + CSIS_R_DMA_INT_SRC);
	if (!status)
		return IRQ_NONE;
	writel(status, cam->dma_cmn + CSIS_R_DMA_INT_SRC);

	if (!(status & BIT(8))) /* DMA_FRM_END ch0 */
		return IRQ_HANDLED;

	spin_lock_irqsave(&cam->buf_lock, flags);
	if (cam->streaming) {
		struct a21s_cam_buf *done = cam->active_buf;
		struct a21s_cam_buf *next = NULL;

		if (done) {
			done->vb.vb2_buf.timestamp = ktime_get_ns();
			done->vb.sequence = cam->sequence++;
			done->vb.field = V4L2_FIELD_NONE;
			vb2_set_plane_payload(&done->vb.vb2_buf, 0, FRAME_BYTES);
			vb2_buffer_done(&done->vb.vb2_buf, VB2_BUF_STATE_DONE);
		} else {
			cam->sequence++;
		}

		if (!list_empty(&cam->queued_bufs)) {
			next = list_first_entry(&cam->queued_bufs,
						struct a21s_cam_buf, list);
			list_del(&next->list);
			cam->active_buf = next;
			a21s_cam_set_dma_addr(cam, next->dma_addr);
		} else {
			cam->active_buf = NULL;
			a21s_cam_set_dma_addr(cam, cam->scratch_dma);
		}
	}
	spin_unlock_irqrestore(&cam->buf_lock, flags);

	return IRQ_HANDLED;
}

static int a21s_cam_enable_is_clks(struct a21s_cam *cam)
{
	static const unsigned int ids[] = {
		CLK_GOUT_IS_SYSREG_PCLK,
		CLK_GOUT_IS_CSIS0_ACLK,
		CLK_GOUT_IS_CSIS1_ACLK,
		CLK_GOUT_IS_CSIS2_ACLK,
		CLK_GOUT_IS_CSIS_DMA_CLK,
		CLK_GOUT_IS_IPP_CLK,
		CLK_GOUT_IS_SYSMMU_IS0_CLK,
		CLK_GOUT_IS_SYSMMU_IS1_CLK,
		CLK_GOUT_IS_PPMU_IS0_ACLK,
		CLK_GOUT_IS_PPMU_IS0_PCLK,
	};
	struct device_node *np;
	int i, cnt = 0;

	np = of_find_compatible_node(NULL, NULL, "samsung,exynos850-cmu-is");
	if (!np)
		return -ENODEV;

	for (i = 0; i < ARRAY_SIZE(ids); i++) {
		struct of_phandle_args spec = {
			.np = np,
			.args_count = 1,
			.args = { ids[i] },
		};
		struct clk *c = of_clk_get_from_provider(&spec);
		if (!IS_ERR(c)) {
			if (clk_prepare_enable(c) == 0)
				cam->clks[cnt++] = c;
			else
				clk_put(c);
		}
	}
	of_node_put(np);
	cam->n_clks = cnt;
	return 0;
}

static void a21s_cam_disable_is_clks(struct a21s_cam *cam)
{
	int i;

	for (i = 0; i < cam->n_clks; i++) {
		clk_disable_unprepare(cam->clks[i]);
		clk_put(cam->clks[i]);
		cam->clks[i] = NULL;
	}
	cam->n_clks = 0;
}

static int a21s_cam_hw_start(struct a21s_cam *cam)
{
	struct arm_smccc_res smc_res;
	void __iomem *phy_rst = cam->sysreg + SYSREG_IS_PHY_RST_OFF;
	int i, ret;

	/* 1. Ensure pd-is is powered on */
	if (!(readl(cam->pmu + PMU_IS_STAT) & BIT(0))) {
		writel(readl(cam->pmu + PMU_IS_CFG) | BIT(0), cam->pmu + PMU_IS_CFG);
		for (i = 0; i < 100; i++) {
			if (readl(cam->pmu + PMU_IS_STAT) & BIT(0))
				break;
			udelay(100);
		}
	}

	/* 2. Enable CMU_IS clocks (keep TZPC_PCLK untouched/ungated) */
	ret = a21s_cam_enable_is_clks(cam);
	if (ret)
		return ret;

	/* 3. Restore D_TZPC_IS non-secure access */
	arm_smccc_smc(SMC_CMD_PREPARE_PD_ONOFF, EXYNOS_WAKEUP_PD_DOWN,
		      PD_IS_TZPC_ADDR, RUNTIME_PM_TZPC_GROUP,
		      0, 0, 0, 0, &smc_res);

	/* Ensure SYSMMU_IS0 is in bypass mode */
	if (readl(cam->sysmmu0) & BIT(0))
		writel(readl(cam->sysmmu0) & ~BIT(0), cam->sysmmu0);

	/* 4. D-PHY0 isolation bypass & Exynos 850 0503_0008 config */
	writel(readl(cam->pmu + PMU_DPHY_ISO) | BIT(0), cam->pmu + PMU_DPHY_ISO);
	writel(readl(phy_rst) & ~BIT(0), phy_rst);
	udelay(10);

	writel(0x00000002, cam->dphy0 + 0x1018);
	for (i = 0; i < 4; i++) {
		u32 off = i * 0x400;
		u32 v;

		v = readl(cam->dphy0 + 0x143c + off) & ~(3u << 5);
		writel(v, cam->dphy0 + 0x143c + off);
		v = readl(cam->dphy0 + 0x14e0 + off) & ~BIT(0);
		writel(v, cam->dphy0 + 0x14e0 + off);
		v = readl(cam->dphy0 + 0x14ac + off) | BIT(2);
		writel(v, cam->dphy0 + 0x14ac + off);
		v = (readl(cam->dphy0 + 0x14b0 + off) & ~0xffu) | 25u;
		writel(v, cam->dphy0 + 0x14b0 + off);
	}
	writel(readl(phy_rst) | BIT(0), phy_rst);
	udelay(10);

	/* 5. CSIS0 reset & configure: 4 lanes, DUAL pixel, POTF_ONLY, RAW10, 1024x768 */
	writel(BIT(1), cam->csis0 + CSIS_R_CMN_CTRL);
	for (i = 0; i < 20; i++) {
		if (!(readl(cam->csis0 + CSIS_R_CMN_CTRL) & BIT(1)))
			break;
		udelay(10);
	}
	writel((3u << 8), cam->csis0 + CSIS_R_CMN_CTRL);
	writel((1u << 12) | BIT(11) | (0x2bu << 2), cam->csis0 + CSIS_R_ISP_CONFIG_CH0);
	writel((FRAME_H << 16) | FRAME_W, cam->csis0 + CSIS_R_ISP_RESOL_CH0);
	writel(0xffffffff, cam->csis0 + CSIS_R_INT_SRC0);
	writel(0xffffffff, cam->csis0 + CSIS_R_INT_SRC1);
	writel(0xffffffff, cam->csis0 + CSIS_R_FS_INT_SRC);
	writel(0xffffffff, cam->csis0 + CSIS_R_FE_INT_SRC);
	writel(0, cam->csis0 + CSIS_R_INT_MSK0);
	writel(0, cam->csis0 + CSIS_R_INT_MSK1);
	writel(0, cam->csis0 + CSIS_R_FS_INT_MSK);
	writel(0, cam->csis0 + CSIS_R_FE_INT_MSK);
	writel(0xf, cam->csis0 + CSIS_R_UPD_SDW);
	writel((0xfu << 1) | BIT(0), cam->csis0 + CSIS_R_PHY_CMN_CTRL);

	/* 6. SYSREG_IS + CSIS_DMA common (v1.2) + DMA0 VC0 */
	writel(readl(cam->sysreg + SYSREG_IS_GLUE_CON4) | BIT(0),
	       cam->sysreg + SYSREG_IS_GLUE_CON4);
	writel(readl(cam->sysreg + SYSREG_IS_GLUE_CON0) & ~0x3u,
	       cam->sysreg + SYSREG_IS_GLUE_CON0);

	writel(0x2, cam->dma_top + CSIS_DMA_R_ARB_PRI);
	writel(readl(cam->dma_top + CSIS_DMA_R_COMMON_CTRL) | BIT(1),
	       cam->dma_top + CSIS_DMA_R_COMMON_CTRL);
	writel((0x1f0u << 16) | 0x1f0u, cam->dma_top + CSIS_DMA_R_SRAM_SPLIT);
	writel(0x2, cam->dma_top + CSIS_DMA_R_MATRIX);
	writel(0x20, cam->dma_top + CSIS_DMA_R_MAX_MO);
	writel(0x1, cam->dma_top + CSIS_DMA_R_CLK_CTRL);
	udelay(5);

	writel(0, cam->dma_vc0 + CSIS_R_DMA0_CTRL);
	writel(0, cam->dma_vc0 + CSIS_R_DMA0_FCNTSEQ);
	writel(0, cam->dma_vc0 + CSIS_R_DMA0_FMT); /* 2D, legacy, unpacked16, RAW10 */
	writel(FRAME_W, cam->dma_vc0 + CSIS_R_DMA0_RESOL);
	writel(0, cam->dma_cmn + CSIS_R_DMA_OTF_FMT);
	writel(1, cam->dma_cmn + CSIS_R_DMA_DATA_CTRL); /* PRL / POTF */
	writel(0xffffffff, cam->dma_cmn + CSIS_R_DMA_INT_SRC);
	writel(BIT(8), cam->dma_cmn + CSIS_R_DMA_INT_MASK); /* DMA_FRM_END ch0 */
	enable_irq(cam->dma_irq);

	/* Initial buffer address (first queued buf or scratch) */
	if (cam->active_buf)
		a21s_cam_set_dma_addr(cam, cam->active_buf->dma_addr);
	else
		a21s_cam_set_dma_addr(cam, cam->scratch_dma);
	writel(0xf, cam->dma_vc0 + CSIS_R_DMA0_FCNTSEQ);
	writel(BIT(1) | BIT(0), cam->dma_vc0 + CSIS_R_DMA0_CTRL);
	writel(0xf, cam->csis0 + CSIS_R_UPD_SDW);
	writel(readl(cam->csis0 + CSIS_R_CMN_CTRL) | BIT(0), cam->csis0 + CSIS_R_CMN_CTRL);

	/* 7. Power on HI1336 & push Global + 1024x768 + exposure/gain + STREAM ON */
	gpio_out(cam->p_alive, GPA2_OFF, 4, 0);
	s2mpb03_ldo(cam->a_pmic, 7, true);
	s2mpb03_ldo(cam->a_pmic, 3, true);
	s2mpb03_ldo(cam->a_pmic, 2, true);
	gpio_out(cam->p_peri, GPG2_OFF, 5, 1); /* mipi_sel1 = 1 (Front HI1336) */
	mclk1_enable(cam, true);
	msleep(5);
	gpio_out(cam->p_alive, GPA2_OFF, 4, 1);
	msleep(10);

	ret = hi1336_write_table(cam->a_hsi0, sensor_hi1336_setfile_B_Global,
				 ARRAY_SIZE(sensor_hi1336_setfile_B_Global));
	if (!ret)
		ret = hi1336_write_table(cam->a_hsi0,
			sensor_hi1336_setfile_B_4binnig_crop_1024x768_120fps,
			ARRAY_SIZE(sensor_hi1336_setfile_B_4binnig_crop_1024x768_120fps));
	if (!ret) {
		/* Scale line_length_pck x3 (~30fps) so 50MHz IS_BUS has huge margin */
		ret = hi1336_write16(cam->a_hsi0, 0x0206, 0x05dc * 3);
		if (!ret)
			ret = hi1336_write16(cam->a_hsi0, 0x020e, 0x0600);
		if (!ret)
			ret = hi1336_write16(cam->a_hsi0, 0x020a, (u16)cam->exposure);
		if (!ret)
			ret = hi1336_write8(cam->a_hsi0, 0x0213, (u8)cam->again);
	}
	if (!ret)
		ret = hi1336_write16(cam->a_hsi0, 0x0808, 0x0001);
	if (ret) {
		dev_err(&cam->pdev->dev, "HI1336 stream_on failed: %d\n", ret);
		goto err_stop;
	}

	return 0;

err_stop:
	hi1336_write16(cam->a_hsi0, 0x0808, 0x0000);
	disable_irq(cam->dma_irq);
	writel(0, cam->dma_cmn + CSIS_R_DMA_INT_MASK);
	writel(0, cam->dma_vc0 + CSIS_R_DMA0_CTRL);
	writel(0, cam->csis0 + CSIS_R_CMN_CTRL);
	writel(0, cam->csis0 + CSIS_R_PHY_CMN_CTRL);
	gpio_out(cam->p_alive, GPA2_OFF, 4, 0);
	mclk1_enable(cam, false);
	s2mpb03_ldo(cam->a_pmic, 2, false);
	s2mpb03_ldo(cam->a_pmic, 3, false);
	s2mpb03_ldo(cam->a_pmic, 7, false);
	a21s_cam_disable_is_clks(cam);
	return ret;
}

static void a21s_cam_hw_stop(struct a21s_cam *cam)
{
	hi1336_write16(cam->a_hsi0, 0x0808, 0x0000);
	msleep(40); /* let in-flight frame finish cleanly */
	disable_irq(cam->dma_irq);
	writel(0, cam->dma_cmn + CSIS_R_DMA_INT_MASK);
	writel(0xffffffff, cam->dma_cmn + CSIS_R_DMA_INT_SRC);
	writel(0, cam->dma_vc0 + CSIS_R_DMA0_CTRL);
	msleep(5);
	writel(0, cam->csis0 + CSIS_R_CMN_CTRL);
	writel(0, cam->csis0 + CSIS_R_PHY_CMN_CTRL);
	gpio_out(cam->p_alive, GPA2_OFF, 4, 0);
	mclk1_enable(cam, false);
	s2mpb03_ldo(cam->a_pmic, 2, false);
	s2mpb03_ldo(cam->a_pmic, 3, false);
	s2mpb03_ldo(cam->a_pmic, 7, false);
	a21s_cam_disable_is_clks(cam);
}

/* ---- VB2 operations ---- */

static int a21s_queue_setup(struct vb2_queue *vq, unsigned int *nbuffers,
			    unsigned int *nplanes, unsigned int sizes[],
			    struct device *alloc_devs[])
{
	if (*nbuffers < 3)
		*nbuffers = 3;
	if (*nplanes)
		return sizes[0] < FRAME_BYTES ? -EINVAL : 0;
	*nplanes = 1;
	sizes[0] = FRAME_BYTES;
	return 0;
}

static int a21s_buf_prepare(struct vb2_buffer *vb)
{
	if (vb2_plane_size(vb, 0) < FRAME_BYTES)
		return -EINVAL;
	vb2_set_plane_payload(vb, 0, FRAME_BYTES);
	return 0;
}

static void a21s_buf_queue(struct vb2_buffer *vb)
{
	struct a21s_cam *cam = vb2_get_drv_priv(vb->vb2_queue);
	struct vb2_v4l2_buffer *vbuf = to_vb2_v4l2_buffer(vb);
	struct a21s_cam_buf *buf = container_of(vbuf, struct a21s_cam_buf, vb);
	unsigned long flags;

	buf->dma_addr = vb2_dma_contig_plane_dma_addr(vb, 0);
	spin_lock_irqsave(&cam->buf_lock, flags);
	list_add_tail(&buf->list, &cam->queued_bufs);
	spin_unlock_irqrestore(&cam->buf_lock, flags);
}

static void a21s_return_all_buffers(struct a21s_cam *cam,
				    enum vb2_buffer_state state)
{
	struct a21s_cam_buf *buf, *tmp;
	unsigned long flags;

	spin_lock_irqsave(&cam->buf_lock, flags);
	if (cam->active_buf) {
		vb2_buffer_done(&cam->active_buf->vb.vb2_buf, state);
		cam->active_buf = NULL;
	}
	list_for_each_entry_safe(buf, tmp, &cam->queued_bufs, list) {
		list_del(&buf->list);
		vb2_buffer_done(&buf->vb.vb2_buf, state);
	}
	spin_unlock_irqrestore(&cam->buf_lock, flags);
}

static int a21s_start_streaming(struct vb2_queue *vq, unsigned int count)
{
	struct a21s_cam *cam = vb2_get_drv_priv(vq);
	unsigned long flags;
	int ret;

	spin_lock_irqsave(&cam->buf_lock, flags);
	cam->sequence = 0;
	if (!list_empty(&cam->queued_bufs)) {
		cam->active_buf = list_first_entry(&cam->queued_bufs,
						   struct a21s_cam_buf, list);
		list_del(&cam->active_buf->list);
	} else {
		cam->active_buf = NULL;
	}
	cam->streaming = true;
	spin_unlock_irqrestore(&cam->buf_lock, flags);

	ret = a21s_cam_hw_start(cam);
	if (ret) {
		spin_lock_irqsave(&cam->buf_lock, flags);
		cam->streaming = false;
		spin_unlock_irqrestore(&cam->buf_lock, flags);
		a21s_return_all_buffers(cam, VB2_BUF_STATE_QUEUED);
		return ret;
	}

	return 0;
}

static void a21s_stop_streaming(struct vb2_queue *vq)
{
	struct a21s_cam *cam = vb2_get_drv_priv(vq);
	unsigned long flags;

	spin_lock_irqsave(&cam->buf_lock, flags);
	cam->streaming = false;
	spin_unlock_irqrestore(&cam->buf_lock, flags);

	a21s_cam_hw_stop(cam);
	a21s_return_all_buffers(cam, VB2_BUF_STATE_ERROR);
}

static const struct vb2_ops a21s_vb2_ops = {
	.queue_setup		= a21s_queue_setup,
	.buf_prepare		= a21s_buf_prepare,
	.buf_queue		= a21s_buf_queue,
	.start_streaming	= a21s_start_streaming,
	.stop_streaming		= a21s_stop_streaming,
};

/* ---- V4L2 controls ---- */

static int a21s_s_ctrl(struct v4l2_ctrl *ctrl)
{
	struct a21s_cam *cam = container_of(ctrl->handler, struct a21s_cam, ctrl_hdl);

	switch (ctrl->id) {
	case V4L2_CID_EXPOSURE:
		cam->exposure = ctrl->val;
		if (cam->streaming)
			return hi1336_write16(cam->a_hsi0, 0x020a, (u16)ctrl->val);
		return 0;
	case V4L2_CID_ANALOGUE_GAIN:
		cam->again = ctrl->val;
		if (cam->streaming)
			return hi1336_write8(cam->a_hsi0, 0x0213, (u8)ctrl->val);
		return 0;
	default:
		return -EINVAL;
	}
}

static const struct v4l2_ctrl_ops a21s_ctrl_ops = {
	.s_ctrl = a21s_s_ctrl,
};

/* ---- V4L2 ioctl operations ---- */

static int a21s_querycap(struct file *file, void *priv, struct v4l2_capability *cap)
{
	strscpy(cap->driver, DRV_NAME, sizeof(cap->driver));
	strscpy(cap->card, "A21s Front HI1336", sizeof(cap->card));
	strscpy(cap->bus_info, "platform:exynos850-csis0", sizeof(cap->bus_info));
	return 0;
}

static int a21s_enum_fmt(struct file *file, void *priv, struct v4l2_fmtdesc *f)
{
	if (f->index > 0)
		return -EINVAL;
	f->pixelformat = V4L2_PIX_FMT_SGBRG10;
	return 0;
}

static void a21s_fill_fmt(struct v4l2_pix_format *pix)
{
	pix->width = FRAME_W;
	pix->height = FRAME_H;
	pix->pixelformat = V4L2_PIX_FMT_SGBRG10;
	pix->field = V4L2_FIELD_NONE;
	pix->bytesperline = FRAME_BPL;
	pix->sizeimage = FRAME_BYTES;
	pix->colorspace = V4L2_COLORSPACE_RAW;
}

static int a21s_g_fmt(struct file *file, void *priv, struct v4l2_format *f)
{
	a21s_fill_fmt(&f->fmt.pix);
	return 0;
}

static int a21s_try_s_fmt(struct file *file, void *priv, struct v4l2_format *f)
{
	a21s_fill_fmt(&f->fmt.pix);
	return 0;
}

static int a21s_enum_framesizes(struct file *file, void *priv,
				struct v4l2_frmsizeenum *fsize)
{
	if (fsize->index > 0 || fsize->pixel_format != V4L2_PIX_FMT_SGBRG10)
		return -EINVAL;
	fsize->type = V4L2_FRMSIZE_TYPE_DISCRETE;
	fsize->discrete.width = FRAME_W;
	fsize->discrete.height = FRAME_H;
	return 0;
}

static int a21s_enum_frameintervals(struct file *file, void *priv,
				    struct v4l2_frmivalenum *fival)
{
	if (fival->index > 0 || fival->pixel_format != V4L2_PIX_FMT_SGBRG10)
		return -EINVAL;
	fival->type = V4L2_FRMIVAL_TYPE_DISCRETE;
	fival->discrete.numerator = 1;
	fival->discrete.denominator = 30;
	return 0;
}

static const struct v4l2_ioctl_ops a21s_ioctl_ops = {
	.vidioc_querycap		= a21s_querycap,
	.vidioc_enum_fmt_vid_cap	= a21s_enum_fmt,
	.vidioc_g_fmt_vid_cap		= a21s_g_fmt,
	.vidioc_s_fmt_vid_cap		= a21s_try_s_fmt,
	.vidioc_try_fmt_vid_cap		= a21s_try_s_fmt,
	.vidioc_enum_framesizes		= a21s_enum_framesizes,
	.vidioc_enum_frameintervals	= a21s_enum_frameintervals,
	.vidioc_reqbufs			= vb2_ioctl_reqbufs,
	.vidioc_querybuf		= vb2_ioctl_querybuf,
	.vidioc_qbuf			= vb2_ioctl_qbuf,
	.vidioc_dqbuf			= vb2_ioctl_dqbuf,
	.vidioc_expbuf			= vb2_ioctl_expbuf,
	.vidioc_streamon		= vb2_ioctl_streamon,
	.vidioc_streamoff		= vb2_ioctl_streamoff,
};

static const struct v4l2_file_operations a21s_fops = {
	.owner		= THIS_MODULE,
	.open		= v4l2_fh_open,
	.release	= vb2_fop_release,
	.read		= vb2_fop_read,
	.poll		= vb2_fop_poll,
	.mmap		= vb2_fop_mmap,
	.unlocked_ioctl	= video_ioctl2,
};

static struct a21s_cam *g_cam;

static int a21s_map_gic_spi(u32 spi)
{
	struct device_node *gic;
	struct irq_fwspec fwspec = { 0 };
	int irq;

	gic = of_find_compatible_node(NULL, NULL, "arm,gic-400");
	if (!gic)
		return -ENODEV;
	fwspec.fwnode = of_fwnode_handle(gic);
	fwspec.param_count = 3;
	fwspec.param[0] = 0; /* GIC_SPI */
	fwspec.param[1] = spi;
	fwspec.param[2] = IRQ_TYPE_LEVEL_HIGH;
	irq = irq_create_fwspec_mapping(&fwspec);
	of_node_put(gic);
	return irq > 0 ? irq : -EINVAL;
}

static int __init a21s_cam_init(void)
{
	struct a21s_cam *cam;
	struct vb2_queue *q;
	int ret;

	cam = kzalloc(sizeof(*cam), GFP_KERNEL);
	if (!cam)
		return -ENOMEM;

	mutex_init(&cam->lock);
	spin_lock_init(&cam->buf_lock);
	INIT_LIST_HEAD(&cam->queued_bufs);
	cam->exposure = 1200;
	cam->again = 32;

	cam->pdev = platform_device_register_simple(DRV_NAME, -1, NULL, 0);
	if (IS_ERR(cam->pdev)) {
		ret = PTR_ERR(cam->pdev);
		goto err_free;
	}
	dma_coerce_mask_and_coherent(&cam->pdev->dev, DMA_BIT_MASK(32));

	cam->pmu     = ioremap(PMU_BASE, PMU_SIZE);
	cam->cmu_top = ioremap(CMU_TOP_BASE, CMU_TOP_SIZE);
	cam->p_alive = ioremap(PINCTRL_ALIVE_BASE, PINCTRL_SIZE);
	cam->p_peri  = ioremap(PINCTRL_PERI_BASE, PINCTRL_SIZE);
	cam->csis0   = ioremap(CSIS0_BASE, CSIS_SIZE);
	cam->dphy0   = ioremap(DPHY0_BASE, DPHY_SIZE);
	cam->sysreg  = ioremap(SYSREG_IS_BASE, SYSREG_IS_SIZE);
	cam->sysmmu0 = ioremap(SYSMMU_IS0_BASE, 0x100);
	cam->dma_top = ioremap(CSIS_DMA_CMN_BASE, 0x200);
	cam->dma_vc0 = ioremap(CSIS_DMA0_VC0_BASE, 0x100);
	cam->dma_cmn = ioremap(CSIS_DMA0_CMN_BASE, 0x100);
	cam->a_pmic  = find_i2c("samsung,exynos850-i2c", "13880000");
	cam->a_hsi0  = find_i2c("samsung,exynos850-hsi2c", "138a0000");
	if (!cam->pmu || !cam->cmu_top || !cam->p_alive || !cam->p_peri ||
	    !cam->csis0 || !cam->dphy0 || !cam->sysreg || !cam->sysmmu0 ||
	    !cam->dma_top || !cam->dma_vc0 || !cam->dma_cmn ||
	    !cam->a_pmic || !cam->a_hsi0) {
		ret = -ENODEV;
		goto err_unmap;
	}

	cam->scratch_cpu = dma_alloc_coherent(&cam->pdev->dev, FRAME_BYTES,
					      &cam->scratch_dma, GFP_KERNEL);
	if (!cam->scratch_cpu) {
		ret = -ENOMEM;
		goto err_unmap;
	}

	cam->dma_irq = a21s_map_gic_spi(DMA0_GIC_SPI);
	if (cam->dma_irq < 0) {
		ret = cam->dma_irq;
		goto err_scratch;
	}
	ret = request_irq(cam->dma_irq, a21s_cam_dma_isr, IRQF_NO_AUTOEN, DRV_NAME, cam);
	if (ret)
		goto err_scratch;

	strscpy(cam->v4l2_dev.name, DRV_NAME, sizeof(cam->v4l2_dev.name));
	ret = v4l2_device_register(&cam->pdev->dev, &cam->v4l2_dev);
	if (ret)
		goto err_irq;

	v4l2_ctrl_handler_init(&cam->ctrl_hdl, 2);
	v4l2_ctrl_new_std(&cam->ctrl_hdl, &a21s_ctrl_ops,
			  V4L2_CID_EXPOSURE, 4, 1520, 1, cam->exposure);
	v4l2_ctrl_new_std(&cam->ctrl_hdl, &a21s_ctrl_ops,
			  V4L2_CID_ANALOGUE_GAIN, 0, 240, 1, cam->again);
	if (cam->ctrl_hdl.error) {
		ret = cam->ctrl_hdl.error;
		goto err_ctrl;
	}
	cam->v4l2_dev.ctrl_handler = &cam->ctrl_hdl;

	q = &cam->queue;
	q->type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
	q->io_modes = VB2_MMAP | VB2_READ | VB2_DMABUF;
	q->drv_priv = cam;
	q->buf_struct_size = sizeof(struct a21s_cam_buf);
	q->ops = &a21s_vb2_ops;
	q->mem_ops = &vb2_dma_contig_memops;
	q->timestamp_flags = V4L2_BUF_FLAG_TIMESTAMP_MONOTONIC;
	q->min_queued_buffers = 2;
	q->lock = &cam->lock;
	q->dev = &cam->pdev->dev;
	ret = vb2_queue_init(q);
	if (ret)
		goto err_ctrl;

	strscpy(cam->vdev.name, "A21s Front HI1336", sizeof(cam->vdev.name));
	cam->vdev.v4l2_dev = &cam->v4l2_dev;
	cam->vdev.queue = q;
	cam->vdev.fops = &a21s_fops;
	cam->vdev.ioctl_ops = &a21s_ioctl_ops;
	cam->vdev.release = video_device_release_empty;
	cam->vdev.lock = &cam->lock;
	cam->vdev.device_caps = V4L2_CAP_VIDEO_CAPTURE | V4L2_CAP_STREAMING |
				V4L2_CAP_READWRITE;
	video_set_drvdata(&cam->vdev, cam);

	ret = video_register_device(&cam->vdev, VFL_TYPE_VIDEO, -1);
	if (ret)
		goto err_ctrl;

	g_cam = cam;
	dev_info(&cam->pdev->dev, "registered /dev/video%d (HI1336 1024x768 SGBRG10, irq=%d)\n",
		 cam->vdev.num, cam->dma_irq);
	return 0;

err_ctrl:
	v4l2_ctrl_handler_free(&cam->ctrl_hdl);
	v4l2_device_unregister(&cam->v4l2_dev);
err_irq:
	free_irq(cam->dma_irq, cam);
err_scratch:
	dma_free_coherent(&cam->pdev->dev, FRAME_BYTES, cam->scratch_cpu, cam->scratch_dma);
err_unmap:
	if (cam->a_hsi0) i2c_put_adapter(cam->a_hsi0);
	if (cam->a_pmic) i2c_put_adapter(cam->a_pmic);
	if (cam->dma_cmn) iounmap(cam->dma_cmn);
	if (cam->dma_vc0) iounmap(cam->dma_vc0);
	if (cam->dma_top) iounmap(cam->dma_top);
	if (cam->sysmmu0) iounmap(cam->sysmmu0);
	if (cam->sysreg)  iounmap(cam->sysreg);
	if (cam->dphy0)   iounmap(cam->dphy0);
	if (cam->csis0)   iounmap(cam->csis0);
	if (cam->p_peri)  iounmap(cam->p_peri);
	if (cam->p_alive) iounmap(cam->p_alive);
	if (cam->cmu_top) iounmap(cam->cmu_top);
	if (cam->pmu)     iounmap(cam->pmu);
	platform_device_unregister(cam->pdev);
err_free:
	kfree(cam);
	return ret;
}

static void __exit a21s_cam_exit(void)
{
	struct a21s_cam *cam = g_cam;

	if (!cam)
		return;
	video_unregister_device(&cam->vdev);
	v4l2_ctrl_handler_free(&cam->ctrl_hdl);
	v4l2_device_unregister(&cam->v4l2_dev);
	free_irq(cam->dma_irq, cam);
	dma_free_coherent(&cam->pdev->dev, FRAME_BYTES, cam->scratch_cpu, cam->scratch_dma);
	i2c_put_adapter(cam->a_hsi0);
	i2c_put_adapter(cam->a_pmic);
	iounmap(cam->dma_cmn);
	iounmap(cam->dma_vc0);
	iounmap(cam->dma_top);
	iounmap(cam->sysmmu0);
	iounmap(cam->sysreg);
	iounmap(cam->dphy0);
	iounmap(cam->csis0);
	iounmap(cam->p_peri);
	iounmap(cam->p_alive);
	iounmap(cam->cmu_top);
	iounmap(cam->pmu);
	platform_device_unregister(cam->pdev);
	kfree(cam);
	g_cam = NULL;
}

module_init(a21s_cam_init);
module_exit(a21s_cam_exit);
MODULE_DESCRIPTION("Samsung Galaxy A21s Exynos 850 V4L2 Camera Driver");
MODULE_LICENSE("GPL");
