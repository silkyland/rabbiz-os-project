// SPDX-License-Identifier: GPL-2.0
/*
 * Samsung Galaxy A21s (SM-A217F, Exynos 850) CSIS1 + D-PHY1 + HI1336
 * live CSI-2 streaming bring-up (Checkpoint 2A).
 *
 * Stepped probe via module param `step`:
 *   step=0: read-only PMU_IS_STAT + PMU_DPHY_ISO
 *   step=1: power on pd-is (PMU + 0x2100)
 *   step=2: + DTZPC restore SMC (0x82000410, 1, 0x14510204, 2)
 *   step=3: + enable CMU_IS clocks
 *   step=4: + read CSIS0/1/2 VERSION + SYSREG_IS_PHY_RST
 *   step=5: + power HI1336, push 1024x768 setB, start CSIS0, verify FS/FE
 *   step=6: + CSIS0 DMA0 RAW10 (16-bit unpacked) capture + frame dump!
 */
#include <linux/arm-smccc.h>
#include <linux/clk.h>
#include <linux/delay.h>
#include <linux/dma-mapping.h>
#include <linux/fs.h>
#include <linux/i2c.h>
#include <linux/io.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/regulator/s2mpb03.h>
#include <dt-bindings/clock/exynos850.h>

#include "hi1336_1024x768.h"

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
#define CSIS1_BASE		0x14410000
#define CSIS2_BASE		0x14420000
#define CSIS_SIZE		0x1000
#define DPHY0_BASE		0x14490000
#define DPHY1_BASE		0x144a0000
#define DPHY_SIZE		0x4000
#define SYSREG_IS_BASE		0x14520000
#define SYSREG_IS_SIZE		0x1000
#define SYSREG_IS_GLUE_CON0	0x0428
#define SYSREG_IS_GLUE_CON2	0x0430
#define SYSREG_IS_GLUE_CON4	0x0438
#define SYSREG_IS_PHY_RST_OFF	0x0500

/* CSIS v1.2 VCDMA registers (Exynos 850 uses CSIS v5.3 core + VCDMA v1.2) */
#define SYSMMU_IS0_BASE		0x14550000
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
#define CSIS_R_DMA0_ACT_FMT	0x0034
#define CSIS_R_DMA0_RESOL	0x0040
#define CSIS_R_DMA0_FCNTSEQ	0x0050
#define CSIS_R_DMA0_FCNTSEQ_ST	0x0054
#define CSIS_R_DMA_DATA_CTRL	0x0000
#define CSIS_R_DMA_INT_MASK	0x0004
#define CSIS_R_DMA_INT_SRC	0x0008
#define CSIS_R_DMA_ERR_CODE	0x0018
#define CSIS_R_DMA_OTF_FMT	0x001c
#define CSIS_DMA_FMT_RAW10_UNP	0x0 /* 2D, legacy, normal(unpack16), RAW10 */

#define FRAME_W			1024
#define FRAME_H			768
#define FRAME_BYTES		(FRAME_W * FRAME_H * 2)

/* CSIS v5.3 registers */
#define CSIS_R_VERSION		0x0000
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
#define CSIS_R_ERR_VRESOL	0x0624
#define CSIS_R_ERR_HRESOL	0x062c
#define CSIS_R_PHY_CMN_CTRL	0x0704

static int step = 4;
module_param(step, int, 0444);
MODULE_PARM_DESC(step, "Max probe step (0..6; 5=CSI-2 FS/FE, 6=+DMA0 RAW10 capture)");

static char *dump_path = "/tmp/hi1336_1024x768.raw16";
module_param(dump_path, charp, 0444);
MODULE_PARM_DESC(dump_path, "Path to save captured RAW10-in-16bit frame (step=6)");

static int hblank_scale = 3;
module_param(hblank_scale, int, 0444);
MODULE_PARM_DESC(hblank_scale, "HI1336 line_length_pck multiplier (default=3)");

static int pixel_mode = 0;
module_param(pixel_mode, int, 0444);
MODULE_PARM_DESC(pixel_mode, "CSIS PIXEL_MODE (0=SING, 1=DUAL, 2=QUAD)");

static int potf = 0;
module_param(potf, int, 0444);
MODULE_PARM_DESC(potf, "CSIS DMA input path (0=OTF, 1=POTF/PRL)");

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

static void mclk1_enable(void __iomem *cmu_top, void __iomem *p_peri, bool on)
{
	u32 v;

	if (on) {
		v = readl(cmu_top + 0x100c) & ~BIT(0);
		writel(v, cmu_top + 0x100c);
		v = readl(cmu_top + 0x1818) & ~0xfu;
		writel(v, cmu_top + 0x1818);
		v = readl(cmu_top + 0x2014) | BIT(21);
		writel(v, cmu_top + 0x2014);
		pin_set_func(p_peri, GPC0_OFF, 1, 2);
	} else {
		pin_set_func(p_peri, GPC0_OFF, 1, 0);
		v = readl(cmu_top + 0x2014) & ~BIT(21);
		writel(v, cmu_top + 0x2014);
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
		if (ret) {
			pr_err("a21s-csis: HI1336 write 0x%04x=0x%04x failed: %d\n",
			       reg, val, ret);
			return ret;
		}
	}
	return 0;
}

static int is_enable_clks(struct clk **clks, int *n_clks)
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
				clks[cnt++] = c;
			else
				clk_put(c);
		}
	}
	of_node_put(np);
	*n_clks = cnt;
	return 0;
}

static int test_hi1336_csi_stream(void __iomem *pmu, void __iomem *c1, void __iomem *sysreg_base,
				  bool do_dma)
{
	void __iomem *cmu_top = ioremap(CMU_TOP_BASE, CMU_TOP_SIZE);
	void __iomem *p_alive = ioremap(PINCTRL_ALIVE_BASE, PINCTRL_SIZE);
	void __iomem *p_peri  = ioremap(PINCTRL_PERI_BASE, PINCTRL_SIZE);
	void __iomem *dphy1   = ioremap(DPHY0_BASE, DPHY_SIZE);
	void __iomem *dma_top = do_dma ? ioremap(CSIS_DMA_CMN_BASE, 0x200) : NULL;
	void __iomem *dma_vc0 = do_dma ? ioremap(CSIS_DMA0_VC0_BASE, 0x100) : NULL;
	void __iomem *dma_cmn = do_dma ? ioremap(CSIS_DMA0_CMN_BASE, 0x100) : NULL;
	void __iomem *sysmmu0 = do_dma ? ioremap(SYSMMU_IS0_BASE, 0x100) : NULL;
	void __iomem *sysreg  = sysreg_base + SYSREG_IS_PHY_RST_OFF;
	struct platform_device *dma_pdev = NULL;
	void *dma_cpu = NULL;
	dma_addr_t dma_addr = 0;
	struct i2c_adapter *a_pmic = find_i2c("samsung,exynos850-i2c", "13880000");
	struct i2c_adapter *a_hsi0 = find_i2c("samsung,exynos850-hsi2c", "138a0000");
	u32 fs = 0, fe = 0, src0 = 0, src1 = 0, ev = 0, eh = 0, dma_int = 0;
	int i, ret = 0, fs_cnt = 0, fe_cnt = 0, dma_fe_cnt = 0;

	if (!cmu_top || !p_alive || !p_peri || !dphy1 || !a_pmic || !a_hsi0 ||
	    (do_dma && (!dma_top || !dma_vc0 || !dma_cmn))) {
		ret = -ENODEV;
		goto out;
	}

	if (do_dma) {
		dma_pdev = platform_device_register_simple("a21s-csis-dma", -1, NULL, 0);
		if (IS_ERR(dma_pdev)) {
			ret = PTR_ERR(dma_pdev);
			dma_pdev = NULL;
			goto out;
		}
		dma_coerce_mask_and_coherent(&dma_pdev->dev, DMA_BIT_MASK(32));
		dma_cpu = dma_alloc_coherent(&dma_pdev->dev, FRAME_BYTES, &dma_addr, GFP_KERNEL);
		if (!dma_cpu) {
			pr_err("a21s-csis: dma_alloc_coherent(%u) failed\n", FRAME_BYTES);
			ret = -ENOMEM;
			goto out;
		}
		memset(dma_cpu, 0xa5, FRAME_BYTES);
		pr_info("a21s-csis: [step 6] DMA buf phys=0x%pad size=%u sysmmu_is0_ctrl=0x%x\n",
			&dma_addr, FRAME_BYTES, sysmmu0 ? readl(sysmmu0) : 0xffffffff);
		if (sysmmu0 && (readl(sysmmu0) & BIT(0)))
			writel(readl(sysmmu0) & ~BIT(0), sysmmu0); /* ensure bypass */
		pr_info("a21s-csis: [step 6] BEFORE top[08]=0x%x [0c]=0x%x [10]=0x%x [18]=0x%x vc0[00]=0x%x [04]=0x%x [30]=0x%x [40]=0x%x [50]=0x%x cmn[08]=0x%x\n",
			readl(dma_top + 0x08), readl(dma_top + 0x0c),
			readl(dma_top + 0x10), readl(dma_top + 0x18),
			readl(dma_vc0 + 0x00), readl(dma_vc0 + 0x04),
			readl(dma_vc0 + 0x30), readl(dma_vc0 + 0x40), readl(dma_vc0 + 0x50),
			readl(dma_cmn + 0x08));
	}

	/* 1. D-PHY1 isolation bypass, reset assert -> cfg -> reset release */
	writel(readl(pmu + PMU_DPHY_ISO) | BIT(0), pmu + PMU_DPHY_ISO);
	writel(readl(sysreg) & ~BIT(0), sysreg);
	udelay(10);

	/* Exynos 850 D-PHY 0503_0008 config (4 lanes, 312 Mbps, settle=25) */
	writel(0x00000002, dphy1 + 0x1018); /* DPHY_ACTRL_SC_06 */
	for (i = 0; i < 4; i++) {
		u32 off = i * 0x400;
		u32 v;

		v = readl(dphy1 + 0x143c + off) & ~(3u << 5);
		writel(v, dphy1 + 0x143c + off);
		v = readl(dphy1 + 0x14e0 + off) & ~BIT(0);
		writel(v, dphy1 + 0x14e0 + off);
		v = readl(dphy1 + 0x14ac + off) | BIT(2);
		writel(v, dphy1 + 0x14ac + off);
		v = (readl(dphy1 + 0x14b0 + off) & ~0xffu) | 25u;
		writel(v, dphy1 + 0x14b0 + off);
	}

	writel(readl(sysreg) | BIT(0), sysreg);
	udelay(10);

	/* 2. CSIS1 reset & configure 4-lane VC0 RAW10 1024x768 */
	writel(BIT(1), c1 + CSIS_R_CMN_CTRL); /* SW_RESET */
	for (i = 0; i < 20; i++) {
		if (!(readl(c1 + CSIS_R_CMN_CTRL) & BIT(1)))
			break;
		udelay(10);
	}
	writel((3u << 8), c1 + CSIS_R_CMN_CTRL); /* 4 lanes, D-PHY (PHY_SEL=0) */
	writel(((u32)(pixel_mode & 3) << 12) | ((u32)(potf & 1) << 11) | (0x2bu << 2) | (0u << 16),
	       c1 + CSIS_R_ISP_CONFIG_CH0);
	writel((768u << 16) | 1024u, c1 + CSIS_R_ISP_RESOL_CH0);
	writel(0xffffffff, c1 + CSIS_R_INT_SRC0);
	writel(0xffffffff, c1 + CSIS_R_INT_SRC1);
	writel(0xffffffff, c1 + CSIS_R_FS_INT_SRC);
	writel(0xffffffff, c1 + CSIS_R_FE_INT_SRC);
	writel(0xffffffff, c1 + CSIS_R_INT_MSK0);
	writel(0xffffffff, c1 + CSIS_R_INT_MSK1);
	writel(0xf, c1 + CSIS_R_FS_INT_MSK);
	writel(0xf, c1 + CSIS_R_FE_INT_MSK);
	writel(0xf, c1 + CSIS_R_UPD_SDW);
	writel((0xfu << 1) | BIT(0), c1 + CSIS_R_PHY_CMN_CTRL); /* 4 data + clk */

	if (do_dma) {
		/* Route CSIS0 OTF -> DMA0 (0x14431000) via SYSREG_IS */
		writel(readl(sysreg_base + SYSREG_IS_GLUE_CON4) | BIT(0),
		       sysreg_base + SYSREG_IS_GLUE_CON4);
		writel(readl(sysreg_base + SYSREG_IS_GLUE_CON0) & ~0x3u,
		       sysreg_base + SYSREG_IS_GLUE_CON0);

		/* Configure CSIS_DMA common (v1.2): ARB_PRI, IP_PROCESSING, SRAM_SPLIT, MATRIX, MAX_MO, CLKGATE_OFF */
		writel(0x2, dma_top + CSIS_DMA_R_ARB_PRI);
		writel(readl(dma_top + CSIS_DMA_R_COMMON_CTRL) | BIT(1),
		       dma_top + CSIS_DMA_R_COMMON_CTRL);
		writel((0x1f0u << 16) | 0x1f0u, dma_top + CSIS_DMA_R_SRAM_SPLIT);
		writel(0x2, dma_top + CSIS_DMA_R_MATRIX);
		writel(0x20, dma_top + CSIS_DMA_R_MAX_MO);
		writel(0x1, dma_top + CSIS_DMA_R_CLK_CTRL);
		udelay(5);

		/* Reset & configure DMA0 VC0 (VCDMA v1.2): 2D, legacy, RAW10 unpacked 16-bit, width=1024 */
		writel(0, dma_vc0 + CSIS_R_DMA0_CTRL);
		writel(0, dma_vc0 + CSIS_R_DMA0_FCNTSEQ);
		writel(CSIS_DMA_FMT_RAW10_UNP, dma_vc0 + CSIS_R_DMA0_FMT);
		writel(FRAME_W, dma_vc0 + CSIS_R_DMA0_RESOL);
		pr_info("a21s-csis: [step 6] AFTER_CFG top[08]=0x%x vc0[04]=0x%x [40]=0x%x [30]=0x%x\n",
			readl(dma_top + 0x08), readl(dma_vc0 + 0x04),
			readl(dma_vc0 + CSIS_R_DMA0_RESOL), readl(dma_vc0 + CSIS_R_DMA0_ACT_CTRL));

		/* Common VC DMA config: OTF_FORMAT=0 (RAW10), INPUT_PATH=potf (0=OTF, 1=PRL) */
		writel(0, dma_cmn + CSIS_R_DMA_OTF_FMT);
		writel(potf ? 1 : 0, dma_cmn + CSIS_R_DMA_DATA_CTRL);
		writel(0xffffffff, dma_cmn + CSIS_R_DMA_INT_SRC);
		writel(0xffffffff, dma_cmn + CSIS_R_DMA_INT_MASK);

		/* Program 4 ring slots with our DMA buffer + enable DMA0 */
		for (i = 0; i < 4; i++)
			writel((u32)dma_addr, dma_vc0 + CSIS_R_DMA0_ADDR1 + i * 4);
		writel(0xf, dma_vc0 + CSIS_R_DMA0_FCNTSEQ);
		writel(BIT(1) | BIT(0), dma_vc0 + CSIS_R_DMA0_CTRL); /* UPDT_PTR_EN + ENABLE */
		writel(0xf, c1 + CSIS_R_UPD_SDW);
	}

	writel(readl(c1 + CSIS_R_CMN_CTRL) | BIT(0), c1 + CSIS_R_CMN_CTRL); /* CSI_EN */

	/* 3. Power on HI1336 & push Global + 1024x768 + stream ON */
	gpio_out(p_alive, GPA2_OFF, 4, 0);
	s2mpb03_ldo(a_pmic, 7, true);
	s2mpb03_ldo(a_pmic, 3, true);
	s2mpb03_ldo(a_pmic, 2, true);
	gpio_out(p_peri, GPG2_OFF, 5, 1); /* mipi_sel1 = 1 (Front HI1336) */
	mclk1_enable(cmu_top, p_peri, true);
	msleep(5);
	gpio_out(p_alive, GPA2_OFF, 4, 1);
	msleep(10);

	ret = hi1336_write_table(a_hsi0, sensor_hi1336_setfile_B_Global,
				 ARRAY_SIZE(sensor_hi1336_setfile_B_Global));
	if (!ret)
		ret = hi1336_write_table(a_hsi0,
			sensor_hi1336_setfile_B_4binnig_crop_1024x768_120fps,
			ARRAY_SIZE(sensor_hi1336_setfile_B_4binnig_crop_1024x768_120fps));
	if (!ret && hblank_scale > 1) {
		/* Widen horizontal blanking (line_length_pck) so 50MHz CSIS_DMA drains cleanly */
		ret = hi1336_write16(a_hsi0, 0x0206, (u16)(0x05dc * hblank_scale));
		if (!ret)
			ret = hi1336_write16(a_hsi0, 0x020e, 0x0600); /* VTS */
		if (!ret)
			ret = hi1336_write16(a_hsi0, 0x020a, 0x05f0); /* exposure */
	}
	if (!ret)
		ret = hi1336_write16(a_hsi0, 0x0808, 0x0001); /* STREAM ON */
	pr_info("a21s-csis: [step 5] HI1336 1024x768 stream_on rc=%d\n", ret);

	/* 4. Poll CSIS1 FS/FE/errors + PHY_STATUS for 250ms */
	pr_info("a21s-csis: [step 5] DPHY1[0x0]=0x%x [0x1000]=0x%x [0x1018]=0x%x [0x14b0]=0x%x\n",
		readl(dphy1 + 0x0000), readl(dphy1 + 0x1000),
		readl(dphy1 + 0x1018), readl(dphy1 + 0x14b0));
	pr_info("a21s-csis: [step 5] PHY_STATUS(before)=0x%08x CMN=0x%08x PHY_CMN=0x%08x\n",
		readl(c1 + 0x0700), readl(c1 + CSIS_R_CMN_CTRL), readl(c1 + CSIS_R_PHY_CMN_CTRL));
	for (i = 0; i < 25 && !ret; i++) {
		u32 f = readl(c1 + CSIS_R_FS_INT_SRC);
		u32 e = readl(c1 + CSIS_R_FE_INT_SRC);
		u32 s0 = readl(c1 + CSIS_R_INT_SRC0);
		u32 s1 = readl(c1 + CSIS_R_INT_SRC1);

		if (i == 5 || i == 15)
			pr_info("a21s-csis: [step 5] poll[%d] PHY_STATUS=0x%08x\n",
				i, readl(c1 + 0x0700));

		if (f) {
			fs |= f;
			fs_cnt++;
			writel(f, c1 + CSIS_R_FS_INT_SRC);
		}
		if (e) {
			fe |= e;
			fe_cnt++;
			writel(e, c1 + CSIS_R_FE_INT_SRC);
		}
		if (s0) {
			src0 |= s0;
			writel(s0, c1 + CSIS_R_INT_SRC0);
		}
		if (s1) {
			src1 |= s1;
			writel(s1, c1 + CSIS_R_INT_SRC1);
		}
		if (do_dma) {
			u32 di = readl(dma_cmn + CSIS_R_DMA_INT_SRC);
			if (di) {
				dma_int |= di;
				if (di & BIT(8)) /* DMA_FRM_END ch0 */
					dma_fe_cnt++;
				writel(di, dma_cmn + CSIS_R_DMA_INT_SRC);
			}
		}
		msleep(10);
	}
	ev = readl(c1 + CSIS_R_ERR_VRESOL);
	eh = readl(c1 + CSIS_R_ERR_HRESOL);
	pr_info("a21s-csis: [step %d] RESULT fs=0x%x(%d) fe=0x%x(%d) src0=0x%x src1=0x%x err_v=0x%x err_h=0x%x\n",
		do_dma ? 6 : 5, fs, fs_cnt, fe, fe_cnt, src0, src1, ev, eh);
	if (do_dma) {
		pr_info("a21s-csis: [step 6] DMA int=0x%x(fe=%d) act_ctrl=0x%x fcnt_st=0x%x err=0x%x\n",
			dma_int, dma_fe_cnt, readl(dma_vc0 + CSIS_R_DMA0_ACT_CTRL),
			readl(dma_vc0 + CSIS_R_DMA0_FCNTSEQ_ST),
			readl(dma_cmn + CSIS_R_DMA_ERR_CODE));
	}

	/* 5. Clean shutdown */
	hi1336_write16(a_hsi0, 0x0808, 0x0000);
	msleep(20); /* let in-flight frame finish before disabling DMA/CSIS */
	if (do_dma) {
		writel(0, dma_vc0 + CSIS_R_DMA0_CTRL);
		msleep(5);
	}
	gpio_out(p_alive, GPA2_OFF, 4, 0);
	mclk1_enable(cmu_top, p_peri, false);
	s2mpb03_ldo(a_pmic, 2, false);
	s2mpb03_ldo(a_pmic, 3, false);
	s2mpb03_ldo(a_pmic, 7, false);
	writel(0, c1 + CSIS_R_CMN_CTRL);
	writel(0, c1 + CSIS_R_PHY_CMN_CTRL);

	/* 6. Analyze & dump captured frame */
	if (do_dma && dma_cpu) {
		const u16 *px = dma_cpu;
		u32 total = FRAME_W * FRAME_H;
		u32 non_sentinel = 0, nonzero = 0;
		u16 pmin = 0xffff, pmax = 0;
		u64 psum = 0;
		u32 k;

		for (k = 0; k < total; k++) {
			u16 v = px[k];
			if (v != 0xa5a5)
				non_sentinel++;
			if (v)
				nonzero++;
			if (v < pmin) pmin = v;
			if (v > pmax) pmax = v;
			psum += v;
		}
		pr_info("a21s-csis: [step 6] PIXELS total=%u written=%u nonzero=%u min=%u max=%u mean=%llu first8=[%u,%u,%u,%u,%u,%u,%u,%u]\n",
			total, non_sentinel, nonzero, pmin, pmax, psum / total,
			px[0], px[1], px[2], px[3], px[4], px[5], px[6], px[7]);

		if (non_sentinel > 0 && dump_path && dump_path[0]) {
			struct file *filp = filp_open(dump_path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
			if (!IS_ERR(filp)) {
				loff_t pos = 0;
				ssize_t wr = kernel_write(filp, dma_cpu, FRAME_BYTES, &pos);
				filp_close(filp, NULL);
				pr_info("a21s-csis: [step 6] dumped %zd bytes to %s\n", wr, dump_path);
			} else {
				pr_err("a21s-csis: [step 6] open %s failed: %ld\n",
				       dump_path, PTR_ERR(filp));
			}
		}
	}

out:
	if (dma_cpu)
		dma_free_coherent(&dma_pdev->dev, FRAME_BYTES, dma_cpu, dma_addr);
	if (dma_pdev)
		platform_device_unregister(dma_pdev);
	if (sysmmu0) iounmap(sysmmu0);
	if (dma_cmn) iounmap(dma_cmn);
	if (dma_vc0) iounmap(dma_vc0);
	if (dma_top) iounmap(dma_top);
	if (a_hsi0) i2c_put_adapter(a_hsi0);
	if (a_pmic) i2c_put_adapter(a_pmic);
	if (dphy1)   iounmap(dphy1);
	if (p_peri)  iounmap(p_peri);
	if (p_alive) iounmap(p_alive);
	if (cmu_top) iounmap(cmu_top);
	return ret;
}

static int __init a21s_csis_init(void)
{
	void __iomem *pmu, *c0, *c1, *c2, *sysreg;
	struct clk *clks[16] = { 0 };
	int n_clks = 0, i;
	u32 stat_before, stat_after;

	pmu = ioremap(PMU_BASE, PMU_SIZE);
	if (!pmu)
		return -ENOMEM;

	stat_before = readl(pmu + PMU_IS_STAT);
	pr_info("a21s-csis: [step 0] pd-is cfg=0x%x stat=0x%x dphy_iso=0x%x\n",
		readl(pmu + PMU_IS_CFG), stat_before, readl(pmu + PMU_DPHY_ISO));
	if (step < 1)
		goto out_pmu;

	if (!(stat_before & BIT(0))) {
		writel(readl(pmu + PMU_IS_CFG) | BIT(0), pmu + PMU_IS_CFG);
		for (i = 0; i < 100; i++) {
			if (readl(pmu + PMU_IS_STAT) & BIT(0))
				break;
			udelay(100);
		}
	}
	stat_after = readl(pmu + PMU_IS_STAT);
	pr_info("a21s-csis: [step 1] pd-is stat=0x%x\n", stat_after);
	if (!(stat_after & BIT(0)) || step < 2)
		goto out_pmu;

	if (step >= 3) {
		is_enable_clks(clks, &n_clks);
		pr_info("a21s-csis: [step 3] enabled %d CMU_IS clocks\n", n_clks);
	}

	{
		struct arm_smccc_res smc_res;

		/* D_TZPC_IS PCLK must remain ungated across EL3 SMC (never disable TZPC_PCLK) */
		arm_smccc_smc(SMC_CMD_PREPARE_PD_ONOFF, EXYNOS_WAKEUP_PD_DOWN,
			      PD_IS_TZPC_ADDR, RUNTIME_PM_TZPC_GROUP,
			      0, 0, 0, 0, &smc_res);
		pr_info("a21s-csis: [step 2] DTZPC smc(0x%lx) ret=0x%lx\n",
			PD_IS_TZPC_ADDR, smc_res.a0);
	}
	if (step < 4)
		goto out_clks;

	c0 = ioremap(CSIS0_BASE, CSIS_SIZE);
	c1 = ioremap(CSIS1_BASE, CSIS_SIZE);
	c2 = ioremap(CSIS2_BASE, CSIS_SIZE);
	sysreg = ioremap(SYSREG_IS_BASE, SYSREG_IS_SIZE);
	if (c0 && c1 && c2 && sysreg) {
		pr_info("a21s-csis: [step 4] CSIS0=0x%08x CSIS1=0x%08x CSIS2=0x%08x SYSREG_PHY=0x%08x GLUE0=0x%x GLUE4=0x%x\n",
			readl(c0), readl(c1), readl(c2),
			readl(sysreg + SYSREG_IS_PHY_RST_OFF),
			readl(sysreg + SYSREG_IS_GLUE_CON0),
			readl(sysreg + SYSREG_IS_GLUE_CON4));
		if (step >= 5)
			test_hi1336_csi_stream(pmu, c0, sysreg, step >= 6);
	}
	if (sysreg) iounmap(sysreg);
	if (c2) iounmap(c2);
	if (c1) iounmap(c1);
	if (c0) iounmap(c0);

out_clks:
	for (i = 0; i < n_clks; i++) {
		clk_disable_unprepare(clks[i]);
		clk_put(clks[i]);
	}
out_pmu:
	iounmap(pmu);
	return -EAGAIN;
}

module_init(a21s_csis_init);
MODULE_DESCRIPTION("Samsung Galaxy A21s Exynos 850 CSIS1 + HI1336 CSI-2 test");
MODULE_LICENSE("GPL");
